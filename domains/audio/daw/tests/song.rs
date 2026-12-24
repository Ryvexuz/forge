//! A 65-second v2 song: audio takes, a MIDI track, three CLAP inserts from
//! two Linux `.so` plugins compiled here from `fixtures/daw_inserts.c`,
//! strip and plugin automation, v1/v2 round trips, stem + master bounce, and
//! live transport through `audio_dsp::sink::DeviceSink` on SDL3's headless
//! drivers (never the runner's speakers).
#![cfg(target_os = "linux")]

use audio_dsp::plugin::{ClapPluginInstance, resolve_clap_include_dir};
use audio_dsp::sink::{DeviceSink, Sink};
use daw::project::{Bounce, Event, Format, Note, Point, Project, Strip};
use daw::transport::Transport;
use daw::{MidiClip, MidiNote, decode_pcm16_wav};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::time::Duration;
use timeline::time::Time;

const RATE: i64 = 48_000;
const SONG_SECONDS: i64 = 65;
const GAIN_PARAM: u32 = 1;
const POLE_PARAM: u32 = 2;

fn t(frames: i64) -> Time {
    Time::from_samples(frames, RATE).unwrap()
}
fn s(seconds: f64) -> Time {
    t((seconds * RATE as f64).round() as i64)
}

/// A fixed directory under Cargo's per-target scratch root, overwritten on
/// each run so repeated runs do not accumulate bounces.
fn scratch() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("daw-song");
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Compiles the fixture into a Linux shared object with the system C compiler.
fn compile(define: Option<&str>, name: &str) -> PathBuf {
    let include =
        resolve_clap_include_dir().expect("staged CLAP SDK headers (stage_linux_native.py)");
    let out = scratch().join(name);
    let cc = std::env::var("CC")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or("cc".into());
    let mut cmd = Command::new(cc);
    cmd.args([
        "-fPIC", "-shared", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-I",
    ])
    .arg(&include)
    .arg("-o")
    .arg(&out)
    .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/daw_inserts.c"));
    if let Some(d) = define {
        cmd.arg(format!("-D{d}"));
    }
    let res = cmd.output().expect("run the C compiler");
    assert!(
        res.status.success(),
        "cc failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    let head = fs::read(&out).unwrap();
    assert_eq!(&head[..4], b"\x7fELF", "expected a Linux shared object");
    out
}

struct Plugins {
    gain: PathBuf,
    pole: PathBuf,
}

fn plugins() -> &'static Plugins {
    static P: OnceLock<Plugins> = OnceLock::new();
    P.get_or_init(|| Plugins {
        gain: compile(None, "daw_gain.so"),
        pole: compile(Some("DAW_ONE_POLE"), "daw_one_pole.so"),
    })
}

fn load(path: &Path, param: u32, value: f64) -> ClapPluginInstance {
    let mut p = ClapPluginInstance::load(path).unwrap();
    p.set_param_value(param, value).unwrap();
    p
}

/// Fresh instances for a bounce, in `Project::inserts` order.
fn fresh(project: &Project) -> Vec<ClapPluginInstance> {
    project
        .inserts()
        .map(|(_, id)| match id {
            "broadsword.test.daw-gain" => ClapPluginInstance::load(&plugins().gain).unwrap(),
            "broadsword.test.daw-one-pole" => ClapPluginInstance::load(&plugins().pole).unwrap(),
            other => panic!("unexpected insert {other}"),
        })
        .collect()
}

fn wav(frames: &[[i16; 2]]) -> Vec<u8> {
    let flat: Vec<i16> = frames.iter().flatten().copied().collect();
    mediaio::encode_pcm16_stereo_wav_bytes(RATE as u32, &flat)
}

/// Drum loop: a decaying 60 Hz thump every half second for 64 seconds.
fn drums() -> Vec<[i16; 2]> {
    (0..64 * RATE)
        .map(|i| {
            let k = (i % (RATE / 2)) as f64 / RATE as f64;
            let v = (std::f64::consts::TAU * 60. * k).sin() * (-k * 18.).exp() * 0.35;
            let c = (v * 32768.).round() as i16;
            [c, c]
        })
        .collect()
}

/// Bass take: a square-ish 55 Hz line, periodic every 0.5 s, 24 seconds long.
fn bass() -> Vec<[i16; 2]> {
    (0..24 * RATE)
        .map(|i| {
            let phase = (i % (RATE / 55)) as f64 / (RATE / 55) as f64;
            let v = if phase < 0.5 { 0.2 } else { -0.2 };
            let c = (v * 32768.) as i16;
            [c, c / 2]
        })
        .collect()
}

/// Two bars of a three-voice chord progression per 8 s, 64 s total.
fn keys() -> Vec<Note> {
    let chords = [[60, 64, 67], [57, 60, 64], [53, 57, 60], [55, 59, 62]];
    let mut notes = vec![];
    for bar in 0..32 {
        for &pitch in &chords[bar % 4] {
            notes.push(Note {
                tick: t(bar as i64 * 2 * RATE).0,
                length: t(2 * RATE - RATE / 10).0,
                pitch,
                velocity: 70,
            });
        }
    }
    notes
}

struct Song {
    project: Project,
    bounce: Bounce,
    saved: Vec<u8>,
}

fn build_song() -> Song {
    let p = plugins();
    let mut song = Project::new_v2(t(SONG_SECONDS * RATE)).unwrap();
    assert_eq!(song.format(), Format::V2);
    song.import("Drums", t(0), &wav(&drums())).unwrap();
    song.record("Bass", s(8.), &bass()).unwrap();
    song.place("Bass", s(9.), s(1.), s(20.)).unwrap();
    song.punch("Bass", s(26.), &vec![[-3000, 3000]; (RATE / 2) as usize])
        .unwrap();
    song.add_midi("Keys", keys()).unwrap();
    // Strip automation: drums fade in over 2 s, bass pans and feeds a delay.
    song.set_strip(
        "Drums",
        Strip {
            gain: vec![
                Point { tick: 0, value: 0. },
                Point {
                    tick: s(2.).0,
                    value: 1.,
                },
            ],
            ..Strip::default()
        },
    )
    .unwrap();
    song.set_strip(
        "Bass",
        Strip {
            pan: 0.2,
            send: vec![Point {
                tick: s(9.).0,
                value: 0.3,
            }],
            delay_samples: (RATE / 4) as u64,
            feedback: 0.25,
            ..Strip::default()
        },
    )
    .unwrap();
    // Insert chains with plugin automation at exact samples.
    let bass_events = vec![
        Event {
            tick: s(15.).0,
            param: GAIN_PARAM.into(),
            value: 0.5,
        },
        Event {
            tick: s(20.).0,
            param: GAIN_PARAM.into(),
            value: 1.0,
        },
    ];
    song.push_insert("Bass", load(&p.gain, GAIN_PARAM, 1.0), bass_events)
        .unwrap();
    song.push_insert("Keys", load(&p.pole, POLE_PARAM, 0.2), vec![])
        .unwrap();
    let keys_events = vec![Event {
        tick: s(30.).0,
        param: GAIN_PARAM.into(),
        value: 1.5,
    }];
    song.push_insert("Keys", load(&p.gain, GAIN_PARAM, 1.0), keys_events)
        .unwrap();
    song.set_master(0.9, false).unwrap();
    let bounce = song.bounce_chain(fresh(&song)).unwrap();
    let saved = song.save().unwrap();
    Song {
        project: song,
        bounce,
        saved,
    }
}

fn song() -> &'static Song {
    static SONG: OnceLock<Song> = OnceLock::new();
    SONG.get_or_init(build_song)
}

fn decode(bytes: &[u8]) -> Vec<[i16; 2]> {
    let (rate, pcm) = decode_pcm16_wav(bytes).unwrap();
    assert_eq!(rate, RATE as u32);
    pcm
}

fn rms(x: &[[i16; 2]]) -> f64 {
    (x.iter().map(|f| f64::from(f[0]).powi(2)).sum::<f64>() / x.len() as f64).sqrt()
}

fn window(x: &[[i16; 2]], from: f64, to: f64) -> &[[i16; 2]] {
    &x[(from * RATE as f64) as usize..(to * RATE as f64) as usize]
}

#[test]
fn sixty_five_second_song_bounces_stems_master_and_round_trips_v2() {
    let song = song();
    let n = (SONG_SECONDS * RATE) as usize;
    assert!(song.project.duration().0 > t(60 * RATE).0);
    assert_eq!(
        song.project.inserts().collect::<Vec<_>>(),
        [
            ("Bass", "broadsword.test.daw-gain"),
            ("Keys", "broadsword.test.daw-one-pole"),
            ("Keys", "broadsword.test.daw-gain"),
        ]
    );
    let names: Vec<_> = song.bounce.stems.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["Drums", "Bass", "Keys"]);
    for (_, stem) in &song.bounce.stems {
        assert_eq!(decode(stem).len(), n);
    }
    let master = decode(&song.bounce.master);
    assert_eq!(master.len(), n);
    assert!(
        rms(window(&master, 30., 60.)) > 500.,
        "master is near silent"
    );

    // Keys stem = synth -> one-pole (a = 0.2, f32) -> gain (1.0, then 1.5 at
    // exactly 30 s), centered with unity strip gain, quantized once.
    let mut clip = MidiClip::new(RATE as u32);
    for note in keys() {
        clip.add_note(MidiNote {
            pitch: note.pitch as u8,
            velocity: note.velocity as u8,
            start_tick: Time(note.tick).to_samples(RATE).unwrap() as u64,
            duration_ticks: Time(note.length).to_samples(RATE).unwrap() as u64,
        })
        .unwrap();
    }
    let synth = clip.render_stereo(n, RATE as u32, 60.);
    let mut y = [0f32; 2];
    let gain_at = 30 * RATE as usize;
    let expected: Vec<[i16; 2]> = synth
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let g = if i < gain_at { 1.0 } else { 1.5 };
            [0, 1].map(|c| {
                let x = f[c] as f32;
                y[c] += 0.2_f32 * (x - y[c]);
                let out = f64::from((f64::from(y[c]) * g) as f32);
                (out * 32768.).round() as i16
            })
        })
        .collect();
    let keys_stem = decode(&song.bounce.stems[2].1);
    let worst = keys_stem
        .iter()
        .zip(&expected)
        .map(|(a, b)| {
            (i32::from(a[0]) - i32::from(b[0]))
                .abs()
                .max((i32::from(a[1]) - i32::from(b[1])).abs())
        })
        .max()
        .unwrap();
    assert!(
        worst <= 1,
        "Keys chain differs from the reference by {worst} codes"
    );
    // Same chords (bars 12-14 vs 16-18), before and after the 1.5x step.
    let ratio = rms(window(&keys_stem, 32., 38.)) / rms(window(&keys_stem, 24., 30.));
    assert!((ratio - 1.5).abs() < 0.01, "gain step ratio {ratio}");

    // The Bass gain insert halves the take between 15 s and 20 s.
    let bass_stem = decode(&song.bounce.stems[1].1);
    let before = rms(window(&bass_stem, 12., 14.5));
    let ducked = rms(window(&bass_stem, 16., 19.5));
    let after = rms(window(&bass_stem, 21., 23.5));
    assert!((ducked / before - 0.5).abs() < 0.02, "{ducked} vs {before}");
    assert!((after / before - 1.0).abs() < 0.02, "{after} vs {before}");
    // Before the take and after its delay tail the stem is silent.
    assert!(window(&bass_stem, 0., 8.9).iter().all(|f| *f == [0, 0]));

    // Drum fade-in automation.
    let drums_stem = decode(&song.bounce.stems[0].1);
    assert!(rms(window(&drums_stem, 0., 0.5)) < 0.3 * rms(window(&drums_stem, 3., 3.5)));

    // v2 document round trip: byte-identical save and identical render.
    assert!(song.saved.starts_with(b"BSDAW2LE"));
    let reopened = Project::load(&song.saved).unwrap();
    assert_eq!(reopened.format(), Format::V2);
    assert_eq!(reopened.save().unwrap(), song.saved);
    assert_eq!(
        reopened
            .midi_tracks()
            .map(|(n, notes)| (n, notes.len()))
            .collect::<Vec<_>>(),
        [("Keys", 96)]
    );
    let again = reopened.bounce_chain(fresh(&reopened)).unwrap();
    assert_eq!(again.master, song.bounce.master);
    assert_eq!(again.stems, song.bounce.stems);
    // A missing instance fails without audio.
    let mut short = fresh(&reopened);
    short.pop();
    assert!(reopened.bounce_chain(short).is_err());
    assert!(reopened.bounce(None).is_err());

    // Corrupt or truncated v2 documents fail.
    for i in [0, 9, 40, song.saved.len() / 2, song.saved.len() - 1] {
        let mut bad = song.saved.clone();
        bad[i] ^= 1;
        assert!(Project::load(&bad).is_err(), "flip at {i} accepted");
    }
    assert!(Project::load(&song.saved[..song.saved.len() - 1]).is_err());

    // Write the bounce for inspection.
    let dir = scratch().join("bounce");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("song.daw"), &song.saved).unwrap();
    fs::write(dir.join("master.wav"), &song.bounce.master).unwrap();
    for (name, stem) in &song.bounce.stems {
        fs::write(dir.join(format!("stem-{name}.wav")), stem).unwrap();
    }
    println!("song written to {}", dir.display());
}

#[test]
fn v1_documents_stay_compatible_and_upgrade_to_v2() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let v1 = fs::read(fixtures.join("v1_project.daw")).unwrap();
    let v1_master = fs::read(fixtures.join("v1_project.master.wav")).unwrap();
    let mut p = Project::load(&v1).unwrap();
    assert_eq!(p.format(), Format::V1);
    assert_eq!(p.save().unwrap(), v1, "v1 save is no longer byte-identical");
    assert_eq!(p.bounce(None).unwrap().master, v1_master);
    // v1 limits are unchanged.
    assert!(p.add_midi("Keys", keys()).is_err());
    assert!(p.set_duration(t(31 * RATE)).is_err());
    assert!(Project::new(t(30 * RATE + 1)).is_err());
    assert!(
        p.push_insert("Keys", load(&plugins().gain, GAIN_PARAM, 1.0), vec![])
            .is_err()
    );
    p.upgrade();
    let v2 = p.save().unwrap();
    assert!(v2.starts_with(b"BSDAW2LE"));
    let q = Project::load(&v2).unwrap();
    assert_eq!(q.format(), Format::V2);
    assert_eq!(q.save().unwrap(), v2);
    assert_eq!(q.bounce(None).unwrap().master, v1_master);

    // A v1 project with its single CLAP insert round-trips both ways.
    let mut one = Project::new(t(RATE)).unwrap();
    one.record("Take", t(100), &vec![[1000, -1000]; 2000])
        .unwrap();
    let events = vec![Event {
        tick: t(1100).0,
        param: GAIN_PARAM.into(),
        value: 0.5,
    }];
    one.attach("Take", load(&plugins().gain, GAIN_PARAM, 1.0), events)
        .unwrap();
    assert!(
        one.attach("Take", load(&plugins().gain, GAIN_PARAM, 1.0), vec![])
            .is_err(),
        "v1 keeps one insert slot"
    );
    let doc = one.save().unwrap();
    assert!(doc.starts_with(b"BSDAW1LE"));
    let reopened = Project::load(&doc).unwrap();
    assert_eq!(reopened.save().unwrap(), doc);
    let fx = || vec![ClapPluginInstance::load(&plugins().gain).unwrap()];
    let out = reopened.bounce_chain(fx()).unwrap();
    let stem = decode(&out.stems[0].1);
    assert_eq!(stem[1099], [1000, -1000]);
    assert_eq!(stem[1100], [500, -500]);
    let mut up = Project::load(&doc).unwrap();
    up.upgrade();
    let up = Project::load(&up.save().unwrap()).unwrap();
    assert_eq!(up.bounce_chain(fx()).unwrap().stems, out.stems);
}

fn child(case: &str, driver: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", case, "--nocapture", "--test-threads", "1"])
        .env("FORGE_DAW_LIVE_CASE", case)
        .env_remove("SDL_DYNAMIC_API")
        .env_remove("SDL3_DYNAMIC_API")
        .env("SDL_AUDIO_DRIVER", driver);
    cmd
}

fn in_child(case: &str) -> bool {
    std::env::var("FORGE_DAW_LIVE_CASE").as_deref() == Ok(case)
}

/// The song's own master WAV, shared with the child process by path.
fn master_file(case: &str) -> PathBuf {
    // One file per case: parallel parents must not rewrite a child's input.
    let path = scratch().join(format!("{case}.wav"));
    fs::write(&path, &song().bounce.master).unwrap();
    path
}

fn child_transport(block: usize) -> Transport {
    let bytes = fs::read(std::env::var("MASTER_WAV").unwrap()).unwrap();
    let bounce = Bounce {
        master: bytes,
        stems: vec![],
    };
    Transport::from_bounce(&bounce, block).unwrap()
}

#[test]
fn live_transport_plays_the_song_through_device_sink_without_xruns() {
    let case = "live_transport_plays_the_song_through_device_sink_without_xruns";
    if !in_child(case) {
        let status = child(case, "dummy")
            .env("MASTER_WAV", master_file(case))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let mut transport = child_transport(512);
    assert_eq!(transport.frames(), (SONG_SECONDS * RATE) as usize);
    let mut sink = DeviceSink::open_default(RATE as u32, 2, 512).unwrap();
    transport.seek(s(30.)).unwrap();
    let report = transport.play(&mut sink, 4 * RATE as usize).unwrap();
    assert_eq!(report.frames, 4 * RATE as u64);
    assert_eq!(report.xruns, 0);
    assert_eq!(transport.position(), s(34.));
    // Seek and play to the end: the final partial block is zero-padded.
    transport.seek(s(SONG_SECONDS as f64 - 1.)).unwrap();
    let tail = transport.play(&mut sink, usize::MAX).unwrap();
    assert_eq!(tail.frames, RATE as u64);
    assert_eq!(tail.xruns, 0);
    assert!(transport.seek(t(SONG_SECONDS * RATE + 1)).is_err());
    assert!(transport.seek(Time(1)).is_err());
    let ev = sink.finish().unwrap();
    println!("{report:?} {tail:?} {ev:?}");
    assert_eq!(ev.driver, "dummy");
    assert_eq!(ev.ring_underflows, 0);
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
}

#[test]
fn live_transport_delivers_the_bounced_master_sample_exactly() {
    let case = "live_transport_delivers_the_bounced_master_sample_exactly";
    if !in_child(case) {
        let out = scratch().join("device.raw");
        let status = child(case, "disk")
            .env("MASTER_WAV", master_file(case))
            .env("SDL_AUDIO_DISK_OUTPUT_FILE", &out)
            .env("DEVICE_FILE", &out)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let mut transport = child_transport(256);
    let mut sink = DeviceSink::open_default(RATE as u32, 2, 256).unwrap();
    transport.seek(s(40.)).unwrap();
    let report = transport.play(&mut sink, 2 * RATE as usize).unwrap();
    assert_eq!(report.xruns, 0);
    sink.finish().unwrap();
    let played: Vec<f32> = fs::read(std::env::var("DEVICE_FILE").unwrap())
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_ne_bytes(*b))
        .collect();
    let from = 40 * RATE as usize * 2;
    let want = &transport.master()[from..from + 2 * RATE as usize * 2];
    let nonzero = |x: &[f32]| x.as_chunks::<2>().0.iter().position(|f| *f != [0.0, 0.0]);
    let lead = nonzero(&played).unwrap() * 2;
    let first = nonzero(want).unwrap() * 2;
    assert_eq!(&played[lead..lead + want.len() - first], &want[first..]);
}

#[test]
fn live_record_captures_an_overdub_take_while_playing() {
    let case = "live_record_captures_an_overdub_take_while_playing";
    if !in_child(case) {
        let dir = scratch();
        let input = dir.join("overdub-in.raw");
        // Distinct stereo codes, exactly representable after /32768.
        let source: Vec<u8> = (0..4 * RATE)
            .flat_map(|i| {
                let c = ((i % 20_000) - 10_000) as f32 / 32768.;
                [c.to_le_bytes(), (-c).to_le_bytes()].concat()
            })
            .collect();
        fs::write(&input, source).unwrap();
        let status = child(case, "disk")
            .env("MASTER_WAV", master_file(case))
            .env("SDL_AUDIO_DISK_INPUT_FILE", &input)
            .env("SDL_AUDIO_DISK_OUTPUT_FILE", dir.join("overdub-out.raw"))
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let mut transport = child_transport(512);
    transport.seek(s(10.)).unwrap();
    let mut sink = DeviceSink::open_default(RATE as u32, 2, 512).unwrap();
    let cfg = audio_device::config::default_profile().unwrap();
    let mut capture = audio_device::backend::Capture::open(&cfg).unwrap();
    let frames = RATE as usize;
    let (report, take) = transport
        .record(&mut sink, &mut capture, frames, Duration::from_secs(30))
        .unwrap();
    assert_eq!(report.xruns, 0);
    assert_eq!(take.len(), frames);
    let completed = capture.frames_captured();
    // Collecting the take and draining output can take longer than one input
    // ring. A finished overdub must no longer collect unrelated input.
    let playback = sink.finish().unwrap();
    assert!(playback.transport_continuity().is_clean(), "{playback:?}");
    std::thread::sleep(Duration::from_secs_f64(
        2.0 * cfg.ring_capacity_frames as f64 / RATE as f64,
    ));
    let ev = capture.finish().unwrap();
    assert_eq!(ev.frames_captured, completed, "{ev:?}");
    assert_eq!(ev.frames_read, frames as u64);
    assert_eq!(ev.frames_dropped, 0, "{ev:?}");
    assert!(ev.transport_continuity().is_clean(), "{ev:?}");
    // The captured frames are contiguous input frames: L = c, R = -c, +1 per frame.
    let first = take.iter().position(|f| *f != [0, 0]).unwrap();
    for w in take[first..].windows(2) {
        let next = if w[0][0] == 9_999 {
            -10_000
        } else {
            w[0][0] + 1
        };
        assert_eq!(w[1], [next, -next], "gap or repeat in the captured take");
    }
    // The overdub becomes an ordinary take and bounces bit-exactly.
    let mut p = Project::new_v2(t(2 * RATE)).unwrap();
    p.record("Overdub", t(0), &take).unwrap();
    let out = p.bounce_chain(vec![]).unwrap();
    assert_eq!(&decode(&out.stems[0].1)[..frames], take.as_slice());
}

fn fixture_transport() -> Transport {
    let bounce = Bounce {
        master: include_bytes!(
            "../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav"
        )
        .to_vec(),
        stems: Vec::new(),
    };
    Transport::from_bounce(&bounce, 512).unwrap()
}

#[test]
fn a_single_block_overdub_starts_the_guide_before_capture_returns() {
    let case = "a_single_block_overdub_starts_the_guide_before_capture_returns";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let mut transport = fixture_transport();
    let cfg = audio_device::config::default_profile().unwrap();
    let mut capture = audio_device::backend::Capture::open(&cfg).unwrap();
    let mut sink = DeviceSink::open_default(RATE as u32, 2, 512).unwrap();
    assert!(sink.prefill_frames() > 512);
    let (report, take) = transport
        .record(&mut sink, &mut capture, 512, Duration::from_secs(30))
        .unwrap();
    assert!(sink.is_running());
    assert_eq!((report.frames, report.blocks, take.len()), (512, 1, 512));
    assert_eq!(report.xruns, 0);
    assert_eq!(transport.position(), t(512));
    // An intentional tail shorter than a device request is not starvation.
    std::thread::sleep(Duration::from_millis(120));
    let output = sink.finish().unwrap();
    assert_eq!((output.frames_submitted, output.frames_written), (512, 512));
    assert!(output.transport_continuity().is_clean(), "{output:?}");
    let input = capture.finish().unwrap();
    assert_eq!(input.frames_read, 512);
    assert!(input.transport_continuity().is_clean(), "{input:?}");
}

#[test]
fn overdub_checks_the_whole_take_before_opening_the_capture_interval() {
    let case = "overdub_checks_the_whole_take_before_opening_the_capture_interval";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let mut transport = fixture_transport();
    transport.seek(t(512)).unwrap();
    let cfg = audio_device::config::default_profile().unwrap();
    let mut capture = audio_device::backend::Capture::open(&cfg).unwrap();
    let mut sink = DeviceSink::open_default(RATE as u32, 2, 512).unwrap();
    for frames in [0, transport.frames() - 512 + 1, usize::MAX] {
        assert!(
            transport
                .record(&mut sink, &mut capture, frames, Duration::from_secs(30))
                .is_err()
        );
        assert_eq!(transport.position(), t(512));
        assert!(!sink.is_running());
        assert_eq!(sink.blocks_written(), 0);
    }
    assert!(capture.finish().unwrap_err().contains("never started"));
}

#[test]
fn overdub_refuses_to_adopt_input_queued_before_the_take() {
    let case = "overdub_refuses_to_adopt_input_queued_before_the_take";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let mut transport = fixture_transport();
    let cfg = audio_device::config::default_profile().unwrap();
    let mut capture = audio_device::backend::Capture::open(&cfg).unwrap();
    let mut sink = DeviceSink::open_default(RATE as u32, 2, 512).unwrap();
    capture.start().unwrap();
    let wait = std::time::Instant::now();
    while capture.available_frames() < 512 {
        assert!(wait.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(1));
    }
    let error = transport
        .record(&mut sink, &mut capture, 512, Duration::from_secs(30))
        .unwrap_err();
    assert!(error.contains("unstarted capture"), "{error}");
    assert_eq!(transport.position(), t(0));
    assert_eq!(sink.blocks_written(), 0);
    let evidence = capture.finish().unwrap();
    assert_eq!(evidence.frames_read, 0);
    assert!(evidence.frames_pending >= 512);
}

#[test]
fn rejected_output_does_not_leave_the_input_running() {
    let case = "rejected_output_does_not_leave_the_input_running";
    if !in_child(case) {
        assert!(child(case, "dummy").status().unwrap().success());
        return;
    }
    let mut transport = fixture_transport();
    let cfg = audio_device::config::default_profile().unwrap();
    let mut capture = audio_device::backend::Capture::open(&cfg).unwrap();
    let mut sink = DeviceSink::open_default(44_100, 2, 512).unwrap();
    let error = transport
        .record(&mut sink, &mut capture, 512, Duration::from_secs(30))
        .unwrap_err();
    assert!(error.contains("block format"), "{error}");
    assert_eq!(sink.frames_written(), 0);
    assert_eq!(transport.position(), t(0));
    assert!(
        capture.start().is_err(),
        "failed take still acquiring input"
    );
    assert_eq!(capture.finish().unwrap().frames_read, 0);
}

#[test]
fn transport_is_generic_over_the_offline_null_sink() {
    // The transport is generic over any sink, including the offline NullSink.
    let mut transport = Transport::from_bounce(&song().bounce, 1024).unwrap();
    let mut sink = audio_dsp::sink::NullSink::new(RATE as u32, 1024).unwrap();
    let report = transport.play(&mut sink, usize::MAX).unwrap();
    assert_eq!(report.frames, (SONG_SECONDS * RATE) as u64);
    assert_eq!(report.blocks, (SONG_SECONDS * RATE) as u64 / 1024 + 1);
    assert_eq!(sink.frames_written(), report.blocks * 1024);
    assert_eq!(sink.xruns(), 0);
}
