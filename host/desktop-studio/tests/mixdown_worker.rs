//! Drive the real live mixdown worker from the command palette. The reference
//! deliberately uses the public post-fader renderer and the prior two-copy
//! construction, independently of the live adapter.
mod scratch;

use asset_db::AssetDb;
use audio_dsp::plugin::ClapPluginInstance;
use daw::{
    decode_pcm16_wav,
    project::{Bus, Point, Project, Strip, TrackSend},
};
use desktop_studio::{
    DesktopStudioApp,
    daw_mixdown_bridge::{
        DawMixdownSpec, MasterLimiterSpec, PcmAudio, StemSource, StemSpec, run_daw_mixdown_bridge,
    },
    daw_workspace::{DAW_SAMPLE_RATE, DawWorkspace, samples_to_time},
    studio_shell::StudioId,
    win32_host::{HostEvent, HostKey, translate_key_down},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use timeline::time::Time;
use window_input::latency::FakeClock;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "mixdown job",
        ))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

const RATE: usize = DAW_SAMPLE_RATE as usize;
fn project(folder: &Folder) -> DesktopStudioApp {
    let mut p = Project::new_v2(samples_to_time(RATE as i64).unwrap()).unwrap();
    // Non-musical stereo test vectors. The channels and strips differ.
    let input: Vec<_> = (0..RATE)
        .map(|i| {
            [
                ((i * 101) % 1024) as i16 - 512,
                ((i * 53) % 768) as i16 - 384,
            ]
        })
        .collect();
    p.record("Input", Time(0), &input).unwrap();
    p.record("Other", Time(0), &input[..RATE / 2]).unwrap();
    p.set_strip(
        "Input",
        Strip {
            pan: -0.4,
            gain: vec![Point {
                tick: 0,
                value: 0.75,
            }],
            ..Strip::default()
        },
    )
    .unwrap();
    p.add_aux_bus(Bus {
        gain: 0.5,
        delay_samples: 35,
        feedback: 0.14,
        ..Bus::new("Return")
    })
    .unwrap();
    p.add_track_send(TrackSend::new("Input", "Return", 0.3))
        .unwrap();
    p.add_track_send(TrackSend {
        pre_fader: true,
        ..TrackSend::new("Other", "Return", 0.2)
    })
    .unwrap();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    let ws = app.open_daw_workspace().unwrap();
    ws.load_daw_bytes(&p.save().unwrap()).unwrap();
    app.save_project_as(&folder.0.join("mix.bssession"))
        .unwrap();
    app
}

fn expected(ws: &DawWorkspace, folder: &Path) {
    let bytes = ws.project().save().unwrap();
    let mut dry = Project::load(&bytes).unwrap();
    let mut wet = Project::load(&bytes).unwrap();
    let mut controls = Vec::new();
    for (name, strip) in ws.project().strips() {
        let gain = strip.gain.first().map_or(1., |p| p.value);
        controls.push((name.to_owned(), strip.pan, gain));
        dry.set_strip(name, Strip::default()).unwrap();
    }
    for bus in ws.project().aux_buses() {
        controls.push((bus.name.clone(), 0., bus.gain));
        wet.set_aux_bus(
            &bus.name,
            Bus {
                gain: 1.,
                ..bus.clone()
            },
        )
        .unwrap();
    }
    let render = |p: &Project| {
        let plugins = p
            .inserts()
            .map(|(_, id)| ClapPluginInstance::load(&ws.catalog()[id].path).unwrap())
            .collect();
        p.render_bus_stems(plugins).unwrap()
    };
    let tracks = render(&dry).tracks.into_iter().chain(render(&wet).buses);
    let stems = tracks
        .zip(controls)
        .map(|((tag, samples), (name, pan, gain))| {
            assert_eq!(tag, name);
            let frames: Arc<[[f32; 2]]> = samples.iter().map(|s| s.map(|v| v as f32)).collect();
            StemSpec {
                name,
                pan,
                mute: false,
                gain_db: 20.0 * gain.log10(),
                source: StemSource::Pcm(PcmAudio {
                    sample_rate: DAW_SAMPLE_RATE,
                    frames,
                }),
                start_frame: 0,
                duration_frames: 25,
                fade_in_frames: 0,
                fade_out_frames: 0,
                eq_bands: vec![],
                compressor: None,
                aux_send_gain: 0.,
            }
        })
        .collect();
    let spec = DawMixdownSpec {
        name: "song".into(),
        fps: 25,
        program_frames: 25,
        bpm: ws.bpm(),
        sample_rate: DAW_SAMPLE_RATE,
        stems,
        target_lufs: -16.,
        max_true_peak_dbtp: -1.,
        aux_delay_ms: 0.,
        aux_feedback: 0.,
        master_limiter: Some(MasterLimiterSpec {
            ceiling_db: -1.,
            release_ms: 50.,
            lookahead_samples: 64,
        }),
    };
    fs::create_dir_all(folder).unwrap();
    run_daw_mixdown_bridge(&spec, folder, &mut AssetDb::new()).unwrap();
}

fn compare(folder: &Folder, reference: &str) -> Vec<Vec<[i16; 2]>> {
    let dir = folder.0.join("mix_artifacts/live/daw/song");
    [
        "song_master.wav",
        "stem_Input.wav",
        "stem_Other.wav",
        "stem_Return.wav",
    ]
    .into_iter()
    .map(|name| {
        let pcm = |path: &Path| {
            let (rate, frames) = decode_pcm16_wav(&fs::read(path).unwrap()).unwrap();
            assert_eq!(rate, DAW_SAMPLE_RATE);
            assert_eq!(frames.len(), RATE);
            assert!(frames.iter().any(|s| *s != [0, 0]), "{name}");
            frames
        };
        let actual = pcm(&dir.join(name));
        let expected = pcm(&folder.0.join(reference).join("song").join(name));
        assert_eq!(
            actual.iter().zip(&expected).position(|(a, b)| a != b),
            None,
            "first unequal stereo sample of {name}"
        );
        actual
    })
    .collect()
}

fn start(app: &mut DesktopStudioApp) -> u64 {
    let clock = FakeClock::new(1_000);
    let mut send = |event| assert!(app.handle_window_event(event, &clock).0);
    send(
        translate_key_down(HostKey {
            vk: 'P' as usize,
            ctrl: true,
            shift: true,
            ..HostKey::default()
        })
        .unwrap(),
    );
    for c in "daw_live_mixdown".chars() {
        send(HostEvent::TextChar(c));
    }
    send(
        translate_key_down(HostKey {
            vk: 9,
            captured: true,
            ..HostKey::default()
        })
        .unwrap(),
    );
    for c in "song".chars() {
        send(HostEvent::TextChar(c));
    }
    send(
        translate_key_down(HostKey {
            vk: 13,
            captured: true,
            ..HostKey::default()
        })
        .unwrap(),
    );
    let status = &app.mode_status;
    assert!(status.starts_with("Started live run daw/song"), "{status}");
    status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap()
}
fn gate(app: &mut DesktopStudioApp) -> mpsc::Sender<()> {
    app.bg_pool.set_max_concurrent(1);
    let (release, wait) = mpsc::channel();
    app.bg_pool
        .spawn_job("hold live worker", move |_| {
            let _ = wait.recv();
            Ok("released".into())
        })
        .unwrap();
    release
}

fn finish(app: &mut DesktopStudioApp, id: u64, cancelled: bool) {
    let compute = Instant::now();
    let deadline = compute + Duration::from_secs(120);
    while !app.bg_pool.job_info(id).unwrap().completed {
        assert!(Instant::now() < deadline, "worker {id}");
        std::thread::sleep(Duration::from_millis(1));
    }
    eprintln!("worker wait {:?}", compute.elapsed());
    let start = Instant::now();
    loop {
        app.step_and_render().unwrap();
        if !app.mode_status.starts_with("Started live run") {
            break;
        }
        assert!(Instant::now() < deadline, "publication {}", app.mode_status);
    }
    eprintln!("publication frame {:?}", start.elapsed());
    if cancelled {
        assert!(
            app.mode_status.to_ascii_lowercase().contains("cancel"),
            "{}",
            app.mode_status
        );
    } else {
        assert!(app.check_project_artifacts().unwrap().is_clean());
        assert_eq!(
            app.artifact_index().unwrap().len(),
            6,
            "{}",
            app.mode_status
        );
    }
}

#[test]
fn every_decoded_stem_and_master_match_independent_reference_after_gain_edit() {
    let folder = Folder::new();
    let mut app = project(&folder);
    let mut passes = vec![];
    for (label, gain) in [("first", 0.75), ("edited", 0.25)] {
        app.daw_workspace_mut()
            .unwrap()
            .set_strip_gain("Input", gain)
            .unwrap();
        expected(app.daw_workspace().unwrap(), &folder.0.join(label));
        let release = gate(&mut app);
        let now = Instant::now();
        let id = start(&mut app);
        eprintln!("palette capture {:?}", now.elapsed());
        release.send(()).unwrap();
        finish(&mut app, id, false);
        passes.push(compare(&folder, label));
    }
    for i in [0, 1, 3] {
        assert!(passes[0][i] != passes[1][i], "unchanged output {i}");
    }
    assert!(passes[0][2] == passes[1][2]);
}

#[cfg(target_os = "linux")]
mod clap {
    use super::*;
    // Use the repository's real CLAP gain effect. Add one activation record per
    // pass without replacing any of its processing, state or parameter code.
    fn attach(app: &mut DesktopStudioApp, folder: &Folder) -> PathBuf {
        let source = include_str!("../../../domains/audio/daw/tests/fixtures/daw_inserts.c");
        let marker = folder.0.join("activations");
        let input = folder.0.join("gain.c");
        let plugin = folder.0.join("gain.clap");
        let start = "    (void)rate;";
        assert_eq!(source.matches(start).count(), 1);
        let code = source.replace(
            start,
            r#"    (void)rate;
    FILE *record = fopen(ACTIVATIONS, "a");
    if (!record) return false;
    fprintf(record, "%lu\n", (unsigned long)pthread_self());
    fclose(record);"#,
        );
        fs::write(&input, format!("#include <pthread.h>\n{code}")).unwrap();
        let built =
            std::process::Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()))
                .args(["-fPIC", "-shared", "-std=c11", "-pthread", "-I"])
                .arg(audio_dsp::plugin::resolve_clap_include_dir().unwrap())
                .arg(format!("-DACTIVATIONS={marker:?}"))
                .arg(&input)
                .arg("-o")
                .arg(&plugin)
                .output()
                .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let ws = app.daw_workspace_mut().unwrap();
        let entry = ws.register_plugin_path(&plugin).unwrap();
        ws.push_insert("Input", &entry.identity.id, &[(1, 0.5)], vec![])
            .unwrap();
        marker
    }

    #[test]
    fn queued_song_does_not_touch_clap_and_aux_sends_share_one_worker_pass() {
        let folder = Folder::new();
        let mut app = project(&folder);
        let marker = attach(&mut app, &folder);
        expected(app.daw_workspace().unwrap(), &folder.0.join("legacy"));
        let observed = || fs::read_to_string(&marker).unwrap();
        let before = observed();
        let owner = before.lines().last().unwrap();
        let gate = gate(&mut app);
        let now = Instant::now();
        let job = start(&mut app);
        let capture = now.elapsed();
        let queued = observed();
        let worker = Instant::now();
        gate.send(()).unwrap();
        finish(&mut app, job, false);
        let finished = observed();
        eprintln!(
            "prepare {capture:?}, worker and publish {:?}",
            worker.elapsed()
        );
        compare(&folder, "legacy");
        assert_eq!(
            before, queued,
            "CLAP was activated on the owner during preparation"
        );
        let new: Vec<_> = finished.strip_prefix(&before).unwrap().lines().collect();
        assert_eq!(new.len(), 1, "insert was replayed for aux return");
        assert_ne!(
            new[0], owner,
            "plugin must be instantiated and processed by the worker"
        );
    }

    #[test]
    fn cancelling_a_queued_mix_runs_no_inserts_or_publication() {
        let folder = Folder::new();
        let mut app = project(&folder);
        let marker = attach(&mut app, &folder);
        let before = fs::read(&marker).ok();
        let gate = gate(&mut app);
        let job = start(&mut app);
        app.jobs_panel.refresh_jobs(&app.bg_pool);
        let cancelled = app.jobs_panel.cancel_job(job);
        gate.send(()).unwrap();
        assert!(cancelled);
        finish(&mut app, job, true);
        assert_eq!(app.artifact_index().unwrap().len(), 0);
        assert!(!folder.0.join("mix_artifacts/live/daw/song").exists());
        assert_eq!(
            before,
            fs::read(&marker).ok(),
            "cancelled job already processed inserts"
        );
    }
}
