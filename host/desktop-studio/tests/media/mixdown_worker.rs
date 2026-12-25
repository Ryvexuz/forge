//! Drive the real live mixdown worker from the command palette. The reference
//! deliberately uses the public post-fader renderer and the prior two-copy
//! construction, independently of the live adapter.
use crate::scratch;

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

fn wait_for_publication(app: &mut DesktopStudioApp, id: u64) {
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
}

fn finish(app: &mut DesktopStudioApp, id: u64, cancelled: bool) {
    wait_for_publication(app, id);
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
fn bound_master_survives_a_blocking_mixdown_and_a_different_target_still_works() {
    let folder = Folder::new();
    let mut app = project(&folder);
    app.run_script_text("daw_live_mixdown song").unwrap();
    let root = folder.0.join("mix_artifacts/live/daw");
    let master = root.join("song/song_master.wav");
    let original = fs::read(&master).unwrap();
    app.bind_media_clip(3, &master).unwrap();
    let index = app.artifact_index().unwrap();
    let attempt = app.run_script_text("daw_live_mixdown song -30");
    assert!(
        fs::read(&master).unwrap() == original,
        "bound master replaced"
    );
    let error = attempt.unwrap_err();
    assert!(
        error.contains("bound") && error.contains("song_master.wav"),
        "{error}"
    );
    assert_eq!(index, app.artifact_index().unwrap());
    assert_eq!(app.check_project_artifacts().unwrap().intact, 6);

    app.run_script_text("daw_live_mixdown alternate -30")
        .unwrap();
    assert!(fs::read(root.join("alternate/alternate_master.wav")).unwrap() != original);
    assert!(fs::read(&master).unwrap() == original);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 12);
}

#[test]
fn binding_a_stem_during_a_queued_mixdown_preserves_the_whole_previous_run() {
    let folder = Folder::new();
    let mut app = project(&folder);
    app.run_script_text("daw_live_mixdown song").unwrap();
    let dir = folder.0.join("mix_artifacts/live/daw/song");
    let stem = dir.join("stem_Input.wav");
    let original = fs::read(&stem).unwrap();
    let index = app.artifact_index().unwrap();
    app.daw_workspace_mut()
        .unwrap()
        .set_strip_gain("Input", 0.25)
        .unwrap();
    let release = gate(&mut app);
    let id = start(&mut app);
    app.bind_media_clip(3, &stem).unwrap();
    let records = |app: &DesktopStudioApp| {
        app.workspace
            .context
            .doc
            .db
            .records()
            .cloned()
            .collect::<Vec<_>>()
    };
    let before = records(&app);
    release.send(()).unwrap();
    wait_for_publication(&mut app, id);
    assert!(app.bg_pool.job_info(id).unwrap().succeeded);
    assert!(fs::read(&stem).unwrap() == original, "bound stem replaced");
    let status = &app.mode_status;
    assert!(
        status.contains("discarded") && status.contains("stem_Input.wav"),
        "{status}"
    );
    assert_eq!(index, app.artifact_index().unwrap());
    assert!(records(&app) == before);
    assert_eq!(app.check_project_artifacts().unwrap().intact, 6);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 6);

    assert!(app.unbind_media_clip(3).unwrap());
    let id = start(&mut app);
    finish(&mut app, id, false);
    assert!(fs::read(&stem).unwrap() != original);
}

#[test]
fn muting_the_master_during_a_mix_blocks_publication_until_retry() {
    let folder = Folder::new();
    let mut app = project(&folder);
    for (gain, muted) in [(1.0, true), (0.0, false)] {
        let release = gate(&mut app);
        let id = start(&mut app);
        app.daw_workspace_mut()
            .unwrap()
            .set_master(gain, muted)
            .unwrap();
        release.send(()).unwrap();
        wait_for_publication(&mut app, id);
        assert!(app.bg_pool.job_info(id).unwrap().succeeded);
        assert!(app.mode_status.contains("discarded"), "{}", app.mode_status);
        assert!(app.artifact_index().unwrap().is_empty());
        app.daw_workspace_mut()
            .unwrap()
            .set_master(1.0, false)
            .unwrap();
    }
    let id = start(&mut app);
    finish(&mut app, id, false);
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
    use std::io::{Read, Write};
    use std::os::{fd::AsRawFd, unix::net::UnixStream};

    // Trace the repository's actual CLAP gain effect. The optional socket
    // holds the first *processed* block so that cancellation cannot race it.
    fn attach(app: &mut DesktopStudioApp, folder: &Folder, pause: Option<&UnixStream>) -> PathBuf {
        let source = include_str!("../../../../domains/audio/daw/tests/fixtures/daw_inserts.c");
        let marker = folder.0.join("calls");
        let input = folder.0.join("gain.c");
        let plugin = folder.0.join("gain.clap");
        let trace = r#"
#include <pthread.h>
#include <stdio.h>
#include <sys/socket.h>
static void record_call(char phase) {
    FILE *record = fopen(CALLS, "a");
    if (record) {
        fprintf(record, "%c %lu\n", phase, (unsigned long)pthread_self());
        fclose(record);
    }
}
"#;
        let mut code = format!("{trace}\n{source}");
        for (method, event) in [
            ("plugin_init", 'I'),
            ("plugin_activate", 'A'),
            ("plugin_stop", 'S'),
            ("plugin_deactivate", 'D'),
            ("plugin_destroy", 'X'),
        ] {
            let offset = code.find(&format!("CLAP_ABI {method}(")).unwrap();
            let body = offset + code[offset..].find('{').unwrap() + 1;
            code.insert_str(body, &format!(" record_call('{event}');"));
        }
        let done = "    return CLAP_PROCESS_CONTINUE;";
        assert_eq!(code.matches(done).count(), 1);
        let block = r#"
    record_call('B');
#ifdef PAUSE_FD
    if (pr->steady_time == 0) {
        char token = '1';
        if (send(PAUSE_FD, &token, 1, MSG_NOSIGNAL) != 1 ||
            recv(PAUSE_FD, &token, 1, 0) != 1) return CLAP_PROCESS_ERROR;
    }
#endif
"#;
        fs::write(&input, code.replace(done, &format!("{block}{done}"))).unwrap();
        let mut cc =
            std::process::Command::new(std::env::var_os("CC").unwrap_or_else(|| "cc".into()));
        if let Some(fd) = pause {
            cc.arg(format!("-DPAUSE_FD={}", fd.as_raw_fd()));
        }
        let built = cc
            .args(["-fPIC", "-shared", "-std=c11", "-pthread", "-I"])
            .arg(audio_dsp::plugin::resolve_clap_include_dir().unwrap())
            .arg(format!("-DCALLS={marker:?}"))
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

    fn assert_worker_calls(before: &str, after: &str, blocks: usize) {
        let owner = before.lines().last().unwrap().split_once(' ').unwrap().1;
        let mut calls = String::new();
        let mut worker = None;
        for call in after.strip_prefix(before).unwrap().lines() {
            let (phase, thread) = call.split_once(' ').unwrap();
            assert_ne!(thread, owner, "plug-in {phase} ran on the UI thread");
            assert_eq!(
                thread,
                *worker.get_or_insert(thread),
                "plug-in changed thread"
            );
            calls.push_str(phase);
        }
        assert_eq!(calls, format!("IA{}SDX", "B".repeat(blocks)));
    }

    #[test]
    fn queued_song_does_not_touch_clap_and_aux_sends_share_one_worker_pass() {
        let folder = Folder::new();
        let mut app = project(&folder);
        let marker = attach(&mut app, &folder, None);
        let registered = fs::read(&marker).unwrap();
        let err = app.run_script_text("daw_live_mixdown song 0").unwrap_err();
        assert!(err.contains("target_lufs 0 outside"), "{err}");
        assert_eq!(
            fs::read(&marker).unwrap(),
            registered,
            "invalid settings loaded CLAP"
        );
        expected(app.daw_workspace().unwrap(), &folder.0.join("legacy"));
        let observed = || fs::read_to_string(&marker).unwrap();
        let before = observed();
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
            "CLAP was loaded on the owner during preparation"
        );
        assert_worker_calls(&before, &finished, RATE.div_ceil(256));
    }

    #[test]
    fn cancelling_a_queued_mix_runs_no_inserts_or_publication() {
        let folder = Folder::new();
        let mut app = project(&folder);
        let marker = attach(&mut app, &folder, None);
        let before = fs::read(&marker).unwrap();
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
            fs::read(&marker).unwrap(),
            "cancelled job already processed inserts"
        );
    }

    #[test]
    fn retired_mix_cancels_queued_clap_before_loading_the_old_plugin() {
        let folder = Folder::new();
        let mut app = project(&folder);
        // The project on disk predates the insert. Reloading the same path
        // must retire its queued job, even though its output cannot publish.
        let marker = attach(&mut app, &folder, None);
        let before = fs::read(&marker).unwrap();
        let release = gate(&mut app);
        let job = start(&mut app);
        app.load_session_from_path(&folder.0.join("mix.bssession"))
            .unwrap();
        assert!(
            app.daw_workspace()
                .unwrap()
                .project()
                .inserts()
                .next()
                .is_none()
        );
        let status = app.mode_status.clone();
        let records = app.workspace.context.doc.db.asset_count();
        release.send(()).unwrap();
        wait_for_publication(&mut app, job);
        assert_eq!(
            fs::read(&marker).unwrap(),
            before,
            "the previous session's queued worker loaded its retired insert"
        );
        app.jobs_panel.refresh_jobs(&app.bg_pool);
        assert_eq!(
            app.jobs_panel.job(job).unwrap().status,
            desktop_studio::jobs_panel::JobStatus::Cancelled
        );
        assert_eq!(app.mode_status, status);
        assert_eq!(app.workspace.context.doc.db.asset_count(), records);
        assert!(app.artifact_index().unwrap().is_empty());
        assert!(!folder.0.join("mix_artifacts/live/daw/song").exists());
    }

    #[test]
    fn cancellation_during_a_real_block_stops_before_the_next_and_releases_the_insert() {
        let folder = Folder::new();
        let mut app = project(&folder);
        let (mut owner, worker) = UnixStream::pair().unwrap();
        owner
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        worker
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        let marker = attach(&mut app, &folder, Some(&worker));
        let before = fs::read_to_string(&marker).unwrap();
        let id = start(&mut app);
        let mut block = [0];
        owner.read_exact(&mut block).unwrap();
        assert_eq!(block, [b'1']);
        let info = app.bg_pool.job_info(id).unwrap();
        assert!(!info.completed && info.progress > 0. && info.progress < 1.);
        assert!(info.summary.contains("rendering DAW tracks"), "{info:?}");
        let now = Instant::now();
        app.step_and_render().unwrap();
        eprintln!("frame during CLAP processing {:?}", now.elapsed());
        // The blocked insert is still preparing inputs. It cannot have
        // produced any files in the bridge folder.
        let stage = fs::read_dir(folder.0.join("mix_artifacts/live/daw"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let notes = stage.join("bridge/notes");
        fs::write(&notes, b"other writer").unwrap();
        app.jobs_panel.refresh_jobs(&app.bg_pool);
        assert!(app.jobs_panel.cancel_job(id));
        owner.write_all(b"1").unwrap();
        finish(&mut app, id, true);
        assert_worker_calls(&before, &fs::read_to_string(&marker).unwrap(), 1);
        assert_eq!(app.artifact_index().unwrap().len(), 0);
        assert!(!folder.0.join("mix_artifacts/live/daw/song").exists());
        assert_eq!(fs::read(notes).unwrap(), b"other writer");
    }

    #[test]
    fn replacing_a_queued_insert_with_an_identical_file_prevents_loading_it() {
        let folder = Folder::new();
        let mut app = project(&folder);
        let marker = attach(&mut app, &folder, None);
        let before = fs::read(&marker).unwrap();
        let release = gate(&mut app);
        let id = start(&mut app);
        let plugin = folder.0.join("gain.clap");
        let replacement = folder.0.join("replacement.clap");
        fs::copy(&plugin, &replacement).unwrap();
        fs::rename(replacement, plugin).unwrap();
        release.send(()).unwrap();
        wait_for_publication(&mut app, id);
        assert!(
            app.mode_status.contains("changed while queued"),
            "{}",
            app.mode_status
        );
        assert_eq!(before, fs::read(&marker).unwrap());
        assert_eq!(app.artifact_index().unwrap().len(), 0);
        assert!(!folder.0.join("mix_artifacts/live/daw/song").exists());
    }

    fn replace_loaded_insert(folder: &Folder) {
        let plugin = folder.0.join("gain.clap");
        let replacement = folder.0.join("next.clap");
        fs::copy(&plugin, &replacement).unwrap();
        fs::rename(&replacement, &plugin).unwrap();
    }

    fn assert_discarded_mix(folder: &Folder, app: &DesktopStudioApp, message: &str) {
        let prefix = desktop_studio::daw_mixdown_bridge::bridge_uri_prefix("song");
        assert!(message.contains("discarded"), "{message}");
        assert!(app.artifact_index().unwrap().is_empty());
        assert!(
            app.workspace
                .context
                .doc
                .db
                .records()
                .all(|r| !r.uri.starts_with(&prefix))
        );
        assert!(!folder.0.join("mix_artifacts/live/daw/song").exists());
    }

    #[test]
    fn insert_adoption_rechecks_a_ready_mix_before_frame_publication() {
        let folder = Folder::new();
        let mut app = project(&folder);
        let marker = attach(&mut app, &folder, None);
        let before = fs::read_to_string(&marker).unwrap();
        let job = start(&mut app);
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let info = app.bg_pool.job_info(job).unwrap();
            if info.completed {
                assert!(info.succeeded, "{info:?}");
                break;
            }
            assert!(Instant::now() < deadline, "{info:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_worker_calls(
            &before,
            &fs::read_to_string(&marker).unwrap(),
            RATE.div_ceil(256),
        );
        replace_loaded_insert(&folder);
        wait_for_publication(&mut app, job);
        assert_discarded_mix(&folder, &app, &app.mode_status);
    }

    #[test]
    fn insert_adoption_rechecks_a_blocking_script_after_processing() {
        let folder = Folder::new();
        let mut app = project(&folder);
        let (mut coordinator, worker) = UnixStream::pair().unwrap();
        coordinator
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        worker
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        let marker = attach(&mut app, &folder, Some(&worker));
        let before = fs::read_to_string(&marker).unwrap();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut block = [0];
                coordinator.read_exact(&mut block).unwrap();
                assert_eq!(block, [b'1']);
                // Keep the old module mapped and atomically replace its path.
                replace_loaded_insert(&folder);
                coordinator.write_all(b"1").unwrap();
            });
            app.run_script_text("daw_live_mixdown song")
        });
        assert_worker_calls(
            &before,
            &fs::read_to_string(&marker).unwrap(),
            RATE.div_ceil(256),
        );
        assert_discarded_mix(&folder, &app, &result.expect_err("moved plug-in input"));
    }
}
