//! Position-following two-car lockstep cross-platform determinism check
//! (moved to L3 `desktop-studio` per ADR 0005 because it composes `crash-race` + `crash-sim`).

use crash_race::net::session::{Input, LockstepSim};
use crash_race::track::Track;
use crash_sim::format::parse;
use crash_sim::input::Script;
use crash_sim::Config;
use desktop_studio::crash_race_host::lockstep::{LockstepRace, LockstepSetup};

#[test]
fn follow_pair_had_impulse_before_refusal() {
    let cfg = Config::default();
    let body = parse(include_str!(
        "../../../../domains/physics/crash-sim/scenarios/car_basic.bsn"
    ))
    .unwrap();
    let track = Track::parse(include_str!(
        "../../../../domains/physics/crash-sim/scenarios/tracks/oval.track"
    ))
    .unwrap();
    let scripts = [
        include_str!("../../../../domains/physics/crash-sim/scenarios/full_brake.input"),
        include_str!("../../../../domains/physics/crash-sim/scenarios/tracks/oval_lap.input"),
    ]
    .map(|text| {
        Script::parse(text)
            .unwrap()
            .lines()
            .iter()
            .map(|line| {
                let convert = |v: f64| {
                    let m = (v * 1000.0).round();
                    assert_eq!(m / 1000.0, v, "input line {}: value {v}", line.number);
                    m as i32
                };
                (
                    line.t,
                    Input {
                        throttle: convert(line.throttle),
                        brake: convert(line.brake),
                        steer: convert(line.steer),
                    },
                )
            })
            .collect::<Vec<_>>()
    });
    let mut race = LockstepRace::new(&LockstepSetup {
        cfg: &cfg,
        body: &body,
        track: &track,
        grid_gap_m: 10.0,
    })
    .unwrap();
    assert!(race.multi().last_impulse_keys().is_empty());
    let tol = cfg.dt / f64::from(cfg.substeps) * 1e-6;
    for tick in 0..2000 {
        let inputs = std::array::from_fn(|car| {
            if tick < 6 {
                return Input::NEUTRAL;
            }
            let t = (tick - 6) as f64 * cfg.dt + tol;
            let script = &scripts[car];
            let n = script.partition_point(|(time, _)| *time <= t);
            script
                .get(n.saturating_sub(1))
                .map_or(Input::NEUTRAL, |(_, input)| *input)
        });
        race.step(tick, inputs);
        assert!(
            race.failure().is_none(),
            "tick={tick} substep={} failure={:?} previous_impulses={:?}",
            race.substeps(),
            race.failure(),
            race.multi().last_impulse_keys()
        );
        if tick == 99 || tick == 199 {
            // Cross-platform pure-Rust `libm::tanh` hashes (replaces MSVC-only `ucrtbase`
            // 0x8c76e69f8437f16d / 0x00bec3e589a2d5ec which differed by 1 ULP from Linux glibc).
            let expected = if tick == 99 {
                0x17f82ea810f0b278
            } else {
                0x1355d814ab6aeb0d
            };
            assert_eq!(race.state_hash(), expected, "tick={tick}");
        }
    }
    println!("follow gate no_refusal");
}
