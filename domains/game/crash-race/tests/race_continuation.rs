//! Game-layer continuation. Feed exact positions to the timers, then use their
//! measured times in the shell. The host suite exercises the vehicle solver.

use std::fs;
use std::path::PathBuf;

use crash_race::ai::{CarState, Driver};
use crash_race::ai_params;
use crash_race::ghost_delta::{GhostLap, GhostSample};
use crash_race::race::lap_stats::LapStatsTracker;
use crash_race::save::Save;
use crash_race::shell::{Shell, ShellArgs};
use crash_race::track::{LapEvent, LapRecord, LapTimer, Track};
use crash_race::vec3::Vec3;

mod run_tmp;

// 300 m by 100 m. The centreline passes the timed gates at 0, 100,
// 400 and 800 m. Start 32 m before the line to separate lap and race clocks.
const CIRCUIT: &str = "\
track 1
width 12
start 0
grid 32
checkpoint 1
checkpoint 4
point 0 0
point 100 0
point 200 0
point 200 100
point 100 100
point 0 100
point -100 100
point -100 0
";

fn position(m: i32) -> Vec3 {
    let (x, z) = match m {
        ..=200 => (m, 0),
        201..=300 => (200, m - 200),
        301..=600 => (500 - m, 100),
        601..=700 => (-100, 700 - m),
        _ => (m - 800, 0),
    };
    Vec3::new(f64::from(x), 0.0, f64::from(z))
}

fn recorded_lap(stop_ticks: usize) -> (LapRecord, GhostLap) {
    let track = Track::parse(CIRCUIT).unwrap();
    let mut timer = LapTimer::new(&track);
    let mut stats = LapStatsTracker::new();
    let mut completed = Vec::new();
    let mut crossings = Vec::new();
    let mut prev = position(-32);
    let dt = 1.0 / 16.0;
    // Remain exactly on gate one during the stop. It must count only once.
    let route = (-31..=100)
        .chain(std::iter::repeat_n(100, stop_ticks))
        .chain(101..=800);
    for (tick, m) in route.enumerate() {
        let next = position(m);
        let t = tick as f64 * dt;
        let events = timer.update(prev, next, t, t + dt).unwrap();
        completed.extend(stats.observe(prev, next, t, t + dt, dt, &events));
        for event in events {
            let at = match event {
                LapEvent::Start { t } => t,
                LapEvent::Checkpoint { t, k, lap } => {
                    assert_eq!(lap, 1);
                    assert_eq!(k, crossings.len());
                    t
                }
                LapEvent::Lap(record) => record.end_t,
            };
            crossings.push(GhostSample {
                distance_m: f64::from(m),
                time_s: at - 2.0,
            });
        }
        prev = next;
    }
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].path_m, 800.0);
    assert_eq!(completed[0].max_speed_mps, 16.0);
    assert_eq!(
        crossings.iter().map(|s| s.distance_m).collect::<Vec<_>>(),
        [0., 100., 400., 800.]
    );
    assert_eq!(timer.laps().len(), 1);
    let lap = timer.laps()[0].clone();
    assert!(lap.valid());
    assert_eq!(lap.start_t, 2.0);
    assert_eq!(timer.best_valid_ms(), Some(lap.time_ms));
    (lap, GhostLap::new(crossings).unwrap())
}

#[test]
fn replay_of_a_stopped_lap_keeps_the_gate_and_time_loss() {
    let clean = recorded_lap(0);
    let delayed = recorded_lap(32);
    assert_eq!(recorded_lap(32), delayed);
    assert_eq!(clean.0.time_ms, 50_000);
    assert_eq!(delayed.0.time_ms, 52_000);
    for (metres, lost) in [(0., 0.), (100., 0.), (400., 2.), (625., 2.), (800., 2.)] {
        let observed = delayed.1.time_at(metres).unwrap();
        assert_eq!(clean.1.delta(metres, observed).unwrap(), lost);
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rematch_abort_and_cold_restart_preserve_only_the_fastest_completed_lap() {
    let path = run_tmp::run_tmp().join("continuation");
    fs::create_dir(&path).unwrap();
    let folder = Folder(path);
    let track = folder.0.join("circuit.track");
    fs::write(&track, CIRCUIT).unwrap();
    let args = ShellArgs {
        data: folder.0.clone(),
        tracks: vec![track.to_str().unwrap().into()],
        cars: vec!["scenarios/car_basic.bsn".into()],
        today: "2026-11-20".into(),
    };
    let save = folder.0.join("best.save");
    let (mut shell, _) = Shell::start(args.clone());
    assert_eq!(shell.event("select"), ["state track_select cursor=0"]);
    assert_eq!(
        shell.event("select"),
        ["state car_select track=circuit cursor=0"]
    );
    let start = shell.event("select");
    assert_eq!(start[0], "state race track=circuit car=car_basic");
    assert_eq!(
        start[1],
        format!(
            "action start_race track=circuit track_file={} car=car_basic car_file=scenarios/car_basic.bsn",
            track.display()
        )
    );
    let slow = recorded_lap(32).0.time_ms;
    let fast = recorded_lap(0).0.time_ms;
    for (time, best) in [(slow, slow), (fast, fast), (slow, fast)] {
        let lines = shell.event(&format!("finished {time}"));
        assert_eq!(lines[0], "state results track=circuit car=car_basic");
        assert_eq!(
            Save::load(&save).unwrap().best["circuit"].seconds,
            best as f64 / 1000.0
        );
        assert_eq!(shell.event("select"), start);
    }
    let before = fs::read(&save).unwrap();
    assert_eq!(
        shell.event("pause"),
        ["state paused track=circuit car=car_basic cursor=0"]
    );
    assert_eq!(
        shell.event("down"),
        ["state paused track=circuit car=car_basic cursor=1"]
    );
    assert_eq!(
        shell.event("select"),
        ["state main cursor=0", "action abort_race"]
    );
    assert_eq!(
        shell.event("finished 1"),
        [
            "state main cursor=0",
            "warn finished ignored: not in a race"
        ]
    );
    drop(shell);
    let (mut restarted, log) = Shell::start(args);
    assert!(
        log.iter()
            .any(|line| line == "best track=circuit seconds=50.000 car=car_basic date=2026-11-20")
    );
    assert_eq!(log.last().unwrap(), "state main cursor=0");
    restarted.event("select");
    restarted.event("select");
    assert_eq!(restarted.event("select"), start);
    assert_eq!(fs::read(save).unwrap(), before);
}

#[test]
fn restarting_the_driver_discards_previous_speed_error_and_replays_every_control() {
    let params = ai_params::parse(include_str!("../scenarios/heat/ai.params")).unwrap();
    let mut driver = Driver::new(params.driver);
    let path = [(0., 0.), (200., 0.), (200., 100.), (0., 100.)];
    let targets = [params.profile.v_max; 4];
    let drive = |driver: &mut Driver| {
        [(0.5, 0.0), (0.5, 1.0), (-0.5, -1.0), (0.0, 0.0)].map(|(error, z)| {
            let state = CarState {
                x: 50.,
                z,
                heading: 0.,
                speed: targets[0] - error,
                wheelbase: 2.5,
                max_steer: 0.5,
            };
            (
                driver.update(&state, &path, &targets, 0.02),
                driver.integral(),
            )
        })
    };
    let expected = drive(&mut driver);
    assert!(expected[0].0.throttle > 0.0 && expected[1].0.throttle > expected[0].0.throttle);
    assert!(expected[1].0.steer < 0.0 && expected[2].0.steer > 0.0);
    assert!(expected[2].0.brake > 0.0 && expected[2].0.throttle == 0.0);
    assert!(expected[3].0.throttle > 0.0 && driver.integral() > 0.0);
    assert_ne!(drive(&mut driver)[0], expected[0]);
    driver.reset();
    assert_eq!(driver.integral(), 0.0);
    assert_eq!(drive(&mut driver), expected);
}
