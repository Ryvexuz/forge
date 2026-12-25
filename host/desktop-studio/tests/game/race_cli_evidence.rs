//! Real headless race CLI, solver, playback and isolated two-peer loopback.
//! The session seed is a handshake field. The separate scripted incident
//! bridge uses a deterministic schedule, with no random-seed or network input.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

use asset_db::AssetDb;
use crash_race::net::session::{
    Input, LockstepSim, RecvError, Role, SendError, Session, SessionConfig, SessionError,
    TcpTransport, Transport,
};
use crash_race::net::{Msg, decode, encode};
use crash_race::track::{LapEvent, Track};
use crash_sim::Config;
use crash_sim::race_hash::multi_state_hash;
use crash_sim_io::replay::{Replay, parse_replay, write_replay};
use desktop_studio::crash_race_bridge::{
    CrashRaceBridgeReport, CrashRaceBridgeSpec, run_crash_race_bridge,
};
use desktop_studio::crash_race_host::lockstep::{LockstepRace, LockstepSetup};
use foundation::json::{JsonValue, parse_json};

use crate::scratch;

const CAR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../domains/physics/crash-sim/scenarios/car_basic.bsn"
);
const OVAL: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../domains/physics/crash-sim/scenarios/tracks/oval.track"
);
const HOST_INPUT: &str = "0 0.5 0 0\n3.50 0 0 0\n6 0 0 0\n";
const GUEST_INPUT: &str = "0 0 0 0\n0.20 0.45 0 0\n3.70 0 0 0\n6 0 0 0\n";
// Same commands as HOST_INPUT with the six-tick transport delay baked in.
const PLAYBACK: &str = "0 0 0 0\n0.06 0.5 0 0\n3.56 0 0 0\n6 0 0 0\n";
const TICKS: u64 = 600;
const SESSION: SessionConfig = SessionConfig {
    seed: 42,
    tick_rate: 100,
    input_delay: 6,
    hash_every: 100,
    timeout: Duration::from_secs(5),
};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "race-evidence",
        ))
    }

    fn oval() -> Self {
        let dir = Self::new();
        for (name, commands) in [
            ("host.input", HOST_INPUT),
            ("guest.input", GUEST_INPUT),
            ("neutral.input", "0 0 0 0\n6 0 0 0\n"),
            ("delayed.input", PLAYBACK),
        ] {
            fs::write(dir.0.join(name), commands).unwrap();
        }
        dir
    }

    fn cli(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_crash-race-cli"));
        cmd.current_dir(&self.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .args(["--body", CAR, "--track", OVAL, "--grid-gap", "10"]);
        cmd
    }

    fn two_car(&self, interval: u64) -> Command {
        let mut cmd = self.cli();
        cmd.args(["--duration", "6", "--net-delay", "6", "--net-hash-every"])
            .arg(interval.to_string());
        cmd
    }

    fn reference(&self, guest_input: &str, interval: u64) -> String {
        let result = self
            .two_car(interval)
            .args(["--input", "host.input", "--input2", guest_input])
            .output()
            .unwrap();
        output(result, 0)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn output(result: Output, code: i32) -> String {
    let text = String::from_utf8(result.stdout).unwrap();
    let err = String::from_utf8(result.stderr).unwrap();
    assert_eq!(result.status.code(), Some(code), "{text}\n{err}");
    assert!(err.is_empty(), "{err}");
    text
}

fn race() -> LockstepRace {
    let cfg = Config::default();
    assert_eq!(cfg.dt, 1.0 / f64::from(SESSION.tick_rate));
    LockstepRace::new(&LockstepSetup {
        cfg: &cfg,
        body: &crash_sim::format::parse(&fs::read_to_string(CAR).unwrap()).unwrap(),
        track: &Track::parse(&fs::read_to_string(OVAL).unwrap()).unwrap(),
        grid_gap_m: 10.,
    })
    .unwrap()
}

// Stated directly in ticks and thousandths, independent of the CLI script parser.
fn inputs(t: u64) -> [Input; 2] {
    [
        Input {
            throttle: if t < 350 { 500 } else { 0 },
            ..Input::NEUTRAL
        },
        Input {
            throttle: if (20..370).contains(&t) { 450 } else { 0 },
            ..Input::NEUTRAL
        },
    ]
}

fn hash_lines(text: &str) -> Vec<&str> {
    text.lines()
        .filter(|l| l.starts_with("hash tick="))
        .collect()
}

fn one<'a>(text: &'a str, prefix: &str) -> &'a str {
    let mut matching = text.lines().filter(|l| l.starts_with(prefix));
    let found = matching
        .next()
        .unwrap_or_else(|| panic!("missing {prefix}"));
    assert!(matching.next().is_none(), "duplicate {prefix}");
    found
}

fn field<'a>(line: &'a str, name: &str) -> &'a str {
    line.split_whitespace()
        .find_map(|s| s.strip_prefix(name))
        .unwrap()
}

#[test]
fn six_seconds_match_every_solver_tick_and_every_recorded_node_on_playback() {
    let dir = Folder::oval();
    let run = dir.reference("guest.input", 1);
    let hashes = hash_lines(&run);
    assert_eq!(hashes.len(), TICKS as usize);
    let mut sim = race();
    let mut recording = Replay::new(Config::default().dt).unwrap();
    recording.push(&sim.multi().sim(0).pos).unwrap();
    for tick in 0..TICKS {
        let controls = tick
            .checked_sub(SESSION.input_delay)
            .map_or([Input::NEUTRAL; 2], inputs);
        sim.step(tick, controls);
        assert!(sim.failure().is_none(), "tick {tick}: {:?}", sim.failure());
        assert_eq!(sim.ticks(), tick + 1);
        assert_eq!(sim.substeps(), (tick + 1) * sim.substeps_per_tick());
        let hash = multi_state_hash(tick, sim.multi()).unwrap();
        assert_eq!(
            hashes[tick as usize],
            format!("hash tick={tick} value={hash:016x}")
        );
        recording.push(&sim.multi().sim(0).pos).unwrap();
    }
    assert_eq!(sim.gap().unwrap().near_substeps, 0);
    let neutral = dir.reference("neutral.input", 1);
    let no_drive = hash_lines(&neutral);
    assert_eq!(no_drive.len(), hashes.len());
    assert_eq!(
        hashes.iter().zip(no_drive).position(|(&a, b)| a != b),
        Some(26)
    );
    assert_eq!(one(&run, "car 1 final "), one(&neutral, "car 1 final "));
    let x = |text: &str| {
        field(one(text, "car 2 final "), "x=")
            .parse::<f64>()
            .unwrap()
    };
    assert!(x(&run) > x(&neutral));

    // The cars never touched. Play slot 1 alone both from a file and from
    // stdin, then compare all trajectory rows to a serialized node recording.
    let file = output(
        dir.cli()
            .args(["--grid-slot", "1", "--input", "delayed.input"])
            .output()
            .unwrap(),
        0,
    );
    let mut child = dir
        .cli()
        .args(["--grid-slot", "1", "--live", "--trajectory-v2"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let sent = child.stdin.take().unwrap().write_all(PLAYBACK.as_bytes());
    let live = output(child.wait_with_output().unwrap(), 0);
    sent.unwrap();
    for key in ["start ", "final "] {
        let from_pair = one(&run, &format!("car 1 {key}"))
            .strip_prefix("car 1 ")
            .unwrap();
        assert_eq!(one(&file, key), from_pair);
        assert_eq!(one(&live, key), from_pair);
    }
    assert_eq!(one(&live, "race: "), one(&file, "race: "));
    assert_eq!(one(&live, "trajectory "), "trajectory v2");
    let replay = parse_replay(&write_replay(&recording)).unwrap();
    assert_eq!(replay, recording);
    assert_eq!(replay.frames.len(), 601);
    assert_ne!(replay.frame(0), replay.frame(600));
    let mut rows = live
        .lines()
        .filter(|line| line.as_bytes().first().is_some_and(u8::is_ascii_digit));
    for (frame, positions) in replay.frames.iter().enumerate() {
        let t = frame as f64 * replay.dt;
        for (index, p) in positions.iter().enumerate() {
            let expected = format!("{t:.4},{index},{:.4},{:.4},{:.4}", p.x, p.y, p.z);
            assert_eq!(rows.next().unwrap(), expected);
        }
    }
    assert_eq!(rows.next(), None);
    eprintln!(
        "{} solver ticks, {} frames with {} nodes, driven x={} vs neutral x={}",
        sim.ticks(),
        replay.frames.len(),
        replay.frames[0].len(),
        x(&run),
        x(&neutral)
    );
}

// Use the CLI's flushed listening announcement to synchronize the guest.
// Never probe a port, bind a public interface, or accept a supplied endpoint.
struct Host {
    process: Option<Child>,
    address: SocketAddr,
}

fn peer(dir: &Folder, seed: u64, input: &str) -> Command {
    let mut cmd = dir.two_car(SESSION.hash_every);
    cmd.args([
        "--input",
        input,
        "--net-timeout",
        "5",
        "--net-connect-timeout",
        "5",
        "--net-seed",
    ])
    .arg(seed.to_string());
    cmd
}

impl Host {
    fn start(dir: &Folder) -> Self {
        let endpoint = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        let child = peer(dir, SESSION.seed, "host.input")
            .arg("--host")
            .arg(endpoint.to_string())
            .spawn()
            .unwrap();
        let mut host = Self {
            process: Some(child),
            address: endpoint,
        };
        let stdout = host.process.as_mut().unwrap().stdout.as_mut().unwrap();
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        let announced: SocketAddr = line
            .trim_end()
            .strip_prefix("net listening addr=")
            .unwrap_or_else(|| panic!("missing CLI listening line: {line:?}"))
            .parse()
            .unwrap();
        assert_eq!(announced.ip(), endpoint.ip());
        assert_ne!(announced.port(), 0);
        host.address = announced;
        host
    }

    fn join_cli(&self, dir: &Folder, seed: u64, code: i32) -> String {
        let result = peer(dir, seed, "guest.input")
            .arg("--join")
            .arg(self.address.to_string())
            .output()
            .unwrap();
        output(result, code)
    }

    fn finish(mut self, code: i32) -> String {
        output(
            self.process.take().unwrap().wait_with_output().unwrap(),
            code,
        )
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(child) = &mut self.process {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn peer_log(role: &str, address: SocketAddr, body: &str, last: &str) -> String {
    format!(
        "net role={role} addr={address} tick_rate=100 input_delay=6 hash_every=100 timeout_s=5.000 seed=42\n{body}{last}\n"
    )
}

#[test]
fn fresh_loopback_peers_repeat_the_local_race_after_a_refused_seed() {
    let dir = Folder::oval();
    let local = dir.reference("guest.input", SESSION.hash_every);
    let hashes = hash_lines(&local);
    assert_eq!(hashes.len(), 6);
    let last = field(hashes[5], "value=");
    let end = format!("net: ok ticks=600 hashes=6 last_hash={last}");
    let run = || {
        let host = Host::start(&dir);
        let address = host.address;
        let guest = host.join_cli(&dir, SESSION.seed, 0);
        let hosting = host.finish(0);
        assert_eq!(guest, peer_log("guest", address, &local, &end));
        assert_eq!(hosting, peer_log("host", address, &local, &end));
    };
    run();
    let host = Host::start(&dir);
    let wrong = SESSION.seed + 1;
    let guest = host.join_cli(&dir, wrong, 1);
    let hosting = host.finish(1);
    let refusal = |a, b| {
        format!(
            "net: FAIL hello mismatch: local seed {a} tick rate 100, remote seed {b} tick rate 100\n"
        )
    };
    assert_eq!(hosting, refusal(SESSION.seed, wrong));
    assert_eq!(guest, refusal(wrong, SESSION.seed));
    run();
}

// As in net_session's altered-input case, change one valid command in flight.
// Both ends run LockstepRace and calculate their hashes from real solver state.
struct SteeringChange {
    tcp: TcpTransport,
    at: u64,
}

impl Transport for SteeringChange {
    fn send_line(&mut self, line: &str) -> Result<(), SendError> {
        let mut packet = decode(line).unwrap();
        if let Msg::Input { tick, steer, .. } = &mut packet
            && *tick == self.at
        {
            assert_eq!(*steer, 0);
            *steer = 300;
            return self.tcp.send_line(&encode(&packet));
        }
        self.tcp.send_line(line)
    }

    fn recv_line(&mut self, timeout: Duration) -> Result<String, RecvError> {
        self.tcp.recv_line(timeout)
    }
}

#[test]
fn desync_discards_the_interval_holding_a_real_start_line_crossing() {
    let dir = Folder::oval();
    let local = dir.reference("guest.input", SESSION.hash_every);
    let lines: Vec<_> = local.lines().collect();
    let crossing = lines
        .iter()
        .position(|s| s.starts_with("car 1 start "))
        .unwrap();
    let prior = lines[..crossing]
        .iter()
        .rposition(|s| s.starts_with("hash "))
        .unwrap();
    let confirmed = format!("{}\n", lines[..=prior].join("\n"));
    let held = lines[crossing..]
        .iter()
        .find(|s| s.starts_with("hash "))
        .unwrap();
    let hash_tick = field(held, "tick=").parse::<u64>().unwrap();
    let reference_hash = u64::from_str_radix(field(held, "value="), 16).unwrap();
    assert_eq!(
        hash_tick - SESSION.hash_every,
        field(lines[prior], "tick=").parse::<u64>().unwrap()
    );
    let sim = race();
    let host = Host::start(&dir);
    let address = host.address;
    let stream = TcpStream::connect_timeout(&address, SESSION.timeout).unwrap();
    let wire = SteeringChange {
        tcp: TcpTransport::new(stream, SESSION.timeout).unwrap(),
        at: hash_tick,
    };
    let mut guest = Session::connect(wire, sim, SESSION, Role::Guest).unwrap();
    for tick in 0..hash_tick {
        let step = guest.advance(inputs(tick)[1]).unwrap();
        assert_eq!(step.tick, tick);
        assert!(guest.sim().failure().is_none());
    }
    let error = guest.advance(inputs(hash_tick)[1]).unwrap_err();
    assert_eq!(guest.advance(Input::NEUTRAL), Err(error.clone()));
    assert_eq!(guest.tick(), hash_tick + 1);
    assert!(guest.sim().failure().is_none());
    let SessionError::Desync {
        tick,
        local,
        remote,
    } = error
    else {
        panic!("{error}")
    };
    assert_eq!(tick, hash_tick);
    assert_eq!(local, reference_hash);
    assert_ne!(local, remote);
    let mut stopped = guest.close();
    let crossing_tick = stopped
        .take_events()
        .into_iter()
        .find_map(|event| {
            if event.car == 1
                && let LapEvent::Start { t } = event.event
            {
                assert_eq!(lines[crossing], format!("car 1 start t={t:.4}"));
                Some(event.tick)
            } else {
                None
            }
        })
        .unwrap();
    assert!(crossing_tick > hash_tick - SESSION.hash_every && crossing_tick <= hash_tick);
    let last = format!("net: FAIL desync at tick {tick} own={remote:016x} peer={local:016x}");
    assert_eq!(host.finish(1), peer_log("host", address, &confirmed, &last));
    eprintln!(
        "last confirmed {}, held {}, {last}",
        lines[prior], lines[crossing]
    );
}

#[test]
fn lost_peer_and_late_hello_cannot_publish_a_speculative_finish() {
    let dir = Folder::oval();
    let local = dir.reference("guest.input", SESSION.hash_every);
    let first = one(&local, "hash tick=99 ");
    let confirmed = format!("{}{first}\n", local.split_once(first).unwrap().0);
    for late_hello in [false, true] {
        let sim = race();
        let host = Host::start(&dir);
        let address = host.address;
        let mut stream = TcpStream::connect_timeout(&address, SESSION.timeout).unwrap();
        let tcp = TcpTransport::new(stream.try_clone().unwrap(), SESSION.timeout).unwrap();
        let mut guest = Session::connect(tcp, sim, SESSION, Role::Guest).unwrap();
        for tick in 0..SESSION.hash_every {
            let step = guest.advance(inputs(tick)[1]).unwrap();
            assert_eq!(step.tick, tick);
            assert!(guest.sim().failure().is_none());
            assert_eq!(step.checked_hash.is_some(), tick == 99);
        }
        let failure = if late_hello {
            // A new hello on the established stream cannot jump into tick 100.
            let hello = Msg::Hello {
                seed: SESSION.seed,
                tick_rate: SESSION.tick_rate,
            };
            writeln!(stream, "{}", encode(&hello)).unwrap();
            "net: FAIL unexpected hello after the session started"
        } else {
            // Both peers already sent inputs through 105 due to the six tick
            // delay. Tick 106 is the first one that needs a missing input.
            "net: FAIL disconnected at tick 106"
        };
        drop(stream);
        drop(guest);
        assert_eq!(
            host.finish(1),
            peer_log("host", address, &confirmed, failure)
        );
    }
}

fn sprint(spec: &CrashRaceBridgeSpec, out: &Folder) -> (CrashRaceBridgeReport, JsonValue) {
    let report = run_crash_race_bridge(spec, &out.0, &mut AssetDb::new()).unwrap();
    let bytes = fs::read(&report.artifact("telemetry").unwrap().path).unwrap();
    assert_eq!(bytes, report.telemetry_json.as_bytes());
    assert!(report.replay.byte_exact);
    assert_eq!(report.replay.run_a_sha256, report.replay.run_b_sha256);
    assert_eq!(asset_db::sha256_hex(&bytes), report.replay.run_a_sha256);
    let data = parse_json(std::str::from_utf8(&bytes).unwrap()).unwrap();
    (report, data)
}

fn frames(data: &JsonValue) -> &[JsonValue] {
    data.get("frames").unwrap().as_array().unwrap()
}

fn car(frame: &JsonValue, id: u64) -> &[JsonValue] {
    frame
        .get("cars")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.as_array().unwrap())
        .find(|row| row[0].as_u64() == Some(id))
        .unwrap()
}

#[test]
fn removing_one_scripted_incident_preserves_the_prefix_and_changes_only_its_car_motion() {
    let mut spec = CrashRaceBridgeSpec::sprint("continuation");
    let (a, b) = (Folder::new(), Folder::new());
    let (both, telemetry) = sprint(&spec, &a);
    spec.incidents.retain(|i| i.car_id != 42);
    let (one, control) = sprint(&spec, &b);
    assert_eq!(both.incidents.len(), 2);
    let light = both.incidents.iter().find(|i| i.car_id == 11).unwrap();
    let heavy = both.incidents.iter().find(|i| i.car_id == 42).unwrap();
    assert_eq!(one.incidents.as_slice(), std::slice::from_ref(light));
    assert!(light.at_ms < heavy.at_ms && !light.retired && heavy.retired);
    assert_eq!(both.car(42).unwrap().time_ms, heavy.at_ms);
    assert_eq!(both.car(42).unwrap().status, "dnf");
    assert_eq!(one.car(42).unwrap().status, "finished");
    for id in [7, 11, 23] {
        assert_eq!(both.car(id).unwrap(), one.car(id).unwrap());
    }

    let actual = frames(&telemetry);
    let clean = frames(&control);
    let tick = |f: &JsonValue| f.get("tick").unwrap().as_u64().unwrap();
    let hz = u64::from(spec.tick_hz);
    let before = actual.partition_point(|f| tick(f) * 1000 < heavy.at_ms * hz);
    assert!(before > 0);
    assert_eq!(&actual[..before], &clean[..before]);
    let retired = actual
        .iter()
        .position(|f| car(f, 42)[7].as_str() == Some("dnf"))
        .unwrap();
    assert!(tick(&actual[retired - 1]) * 1000 <= heavy.at_ms * hz);
    assert!(tick(&actual[retired]) * 1000 >= heavy.at_ms * hz);
    assert_eq!(car(&clean[retired], 42)[7].as_str(), Some("racing"));
    let stopped = car(&actual[retired], 42);
    for frame in &actual[retired..] {
        let row = car(frame, 42);
        assert_eq!(row[7].as_str(), Some("dnf"));
        assert_eq!(row[4].as_f64(), Some(0.0));
        assert_eq!(&row[5..7], &stopped[5..7]);
    }
    assert_ne!(&car(clean.last().unwrap(), 42)[5..7], &stopped[5..7]);

    // Compare the recoverable incident to its measured dwell in the telemetry.
    // Frames are 100 ms apart here. Exclude exact boundary timestamps because
    // the incident clock is rounded to milliseconds.
    assert_eq!(
        light.time_loss_s,
        spec.recovery_s + light.measured_delta_v_mps / spec.a_accel
    );
    let until_ms = light.at_ms + (light.time_loss_s * 1000.0).floor() as u64;
    let held: Vec<_> = actual
        .iter()
        .filter(|f| tick(f) * 1000 > light.at_ms * hz && tick(f) * 1000 < until_ms * hz)
        .map(|f| car(f, 11))
        .collect();
    assert!(held.len() > 1);
    for row in &held {
        assert_eq!(row[7].as_str(), Some("racing"));
        assert_eq!(row[4].as_f64(), Some(0.0));
        assert_eq!(&row[5..7], &held[0][5..7]);
    }
    assert!(actual.iter().any(|f| {
        let row = car(f, 11);
        tick(f) * 1000 > until_ms * hz
            && row[7].as_str() == Some("racing")
            && row[4].as_f64().unwrap() > 0.0
            && row[5..7] != held[0][5..7]
    }));
    eprintln!(
        "matching pre-retirement frames={before}, frozen frames={}, DNF at {} ms",
        held.len(),
        heavy.at_ms
    );
}
