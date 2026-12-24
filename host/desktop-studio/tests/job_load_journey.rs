//! Interactive backlog on the real, bounded pool. Timings are observations.
//! The assertions concern ownership, content and release, independent of speed.
mod scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    background_actions::MeshFormat,
    background_jobs::{BackgroundJobOutcome, BackgroundJobPhase},
    jobs_panel::JobStatus,
    modes_ui::{JobsPanelAction as Panel, ModeUiAction},
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use editor_shell::hotkey::Chord;
use std::{
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

struct Site(PathBuf);

impl Site {
    fn new() -> Self {
        let dir = Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "interactive backlog",
        ));
        fs::create_dir(dir.0.join("project")).unwrap();
        dir
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn project(&self) -> PathBuf {
        self.file("project/work.bssession")
    }

    // A grid with independently checkable vertex, face and byte counts.
    fn mesh(&self) -> (PathBuf, usize) {
        const SIDE: usize = 80;
        let mut obj = String::new();
        for z in 0..=SIDE {
            for x in 0..=SIDE {
                writeln!(obj, "v {x} {} {z}", (x + z) % 3).unwrap();
            }
        }
        for z in 0..SIDE {
            for x in 0..SIDE {
                let a = z * (SIDE + 1) + x + 1;
                let b = a + SIDE + 1;
                writeln!(obj, "f {a} {b} {}", a + 1).unwrap();
                writeln!(obj, "f {} {b} {}", a + 1, b + 1).unwrap();
            }
        }
        let path = self.file("grid.obj");
        fs::write(&path, obj).unwrap();
        (path, SIDE * SIDE * 2)
    }

    fn audio(&self) -> PathBuf {
        let (rate, pcm) = daw::decode_pcm16_wav(include_bytes!(
            "../../../domains/audio/daw/tests/fixtures/v2_project.master.wav"
        ))
        .unwrap();
        assert!(pcm.iter().any(|[l, r]| l != r));
        let path = self.file("stereo.wav");
        fs::write(
            &path,
            mediaio::encode_pcm16_stereo_wav_bytes(rate, &pcm.as_flattened().repeat(40)),
        )
        .unwrap();
        path
    }

    fn clean_project(&self, saved: &[u8]) {
        assert_eq!(fs::read(self.project()).unwrap(), saved);
        let entries: Vec<_> = fs::read_dir(self.file("project"))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(entries, [self.project()]);
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn live(app: &mut App, verb: &str, args: &str) -> u64 {
    app.handle_event(HostEvent::ToggleCommandPalette).unwrap();
    app.command_palette.type_text(verb);
    app.command_palette
        .handle_chord(&Chord::parse("Tab").unwrap());
    assert_eq!(app.command_palette.argument_entry(), Some((verb, "")));
    app.command_palette.type_text(args);
    app.handle_event(HostEvent::TextEnter).unwrap();
    let status = &app.mode_status;
    assert!(status.starts_with("Started live run "), "{status}");
    status
        .rsplit_once('#')
        .unwrap()
        .1
        .trim_end_matches(')')
        .parse()
        .unwrap()
}

fn panel(app: &mut App, action: Panel) {
    app.execute_mode_ui_action(ModeUiAction::JobsPanel(action))
        .unwrap();
}

// Keep submission order deterministic without depending on machine speed.
fn occupy(app: &mut App) -> mpsc::Sender<()> {
    let (release, hold) = mpsc::channel::<()>();
    app.bg_pool
        .spawn_job("hold worker", move |_| {
            let _ = hold.recv();
            Ok("released".into())
        })
        .unwrap();
    release
}

fn retained_payload_bytes(app: &App) -> usize {
    app.workspace
        .context
        .doc
        .db
        .records()
        .map(|record| record.payload.len())
        .sum()
}

fn distribution(label: &str, samples: &mut [Duration]) {
    assert!(!samples.is_empty());
    samples.sort_unstable();
    let percentile = |p: usize| samples[(p * samples.len()).div_ceil(100) - 1].as_secs_f64() * 1e6;
    eprintln!(
        "{label} n={} p50={:.2}us p95={:.2}us p99={:.2}us",
        samples.len(),
        percentile(50),
        percentile(95),
        percentile(99)
    );
}

#[derive(Debug, Default)]
struct Peak {
    concurrent_reads: usize,
    #[cfg(target_os = "linux")]
    rss_bytes: Option<u64>,
    #[cfg(target_os = "linux")]
    threads: Option<usize>,
}

impl Peak {
    #[cfg(target_os = "linux")]
    fn sample(&mut self) {
        // Process-wide samples include allocator caches and native libraries.
        // Nested native threads can inherit the name of their spawning worker.
        let Ok(status) = fs::read_to_string("/proc/self/status") else {
            return;
        };
        if let Some(kib) = status.lines().find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        }) {
            self.rss_bytes = self.rss_bytes.max(Some(kib * 1024));
        }
        if let Some(count) = status
            .lines()
            .find_map(|line| line.strip_prefix("Threads:")?.trim().parse::<usize>().ok())
        {
            self.threads = self.threads.max(Some(count));
        }
    }

    fn observe(path: &Path, stop: mpsc::Receiver<()>) -> Self {
        let expected = fs::read(path).unwrap();
        let mut peak = Self::default();
        loop {
            #[cfg(target_os = "linux")]
            peak.sample();
            assert!(
                fs::read(path).unwrap() == expected,
                "concurrent read changed"
            );
            peak.concurrent_reads += 1;
            match stop.recv_timeout(Duration::from_millis(5)) {
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                _ => return peak,
            }
        }
    }
}

fn checked_files(site: &Site, app: &App) -> Vec<(String, String)> {
    let mut records = Vec::new();
    for file in app.artifact_index().unwrap().records() {
        let path = site.file("project").join(file.path());
        let bytes = fs::read(&path).unwrap();
        let digest = asset_db::sha256_hex(&bytes);
        assert_eq!(bytes.len() as u64, file.bytes());
        assert_eq!(digest, file.sha256(), "{}", file.path());
        records.push((file.path().to_owned(), digest));
    }
    records.sort();
    records
}

#[test]
fn constrained_backlog_publishes_each_output_once_and_reopens_the_same_files() {
    let site = Site::new();
    let (mesh, triangles) = site.mesh();
    let audio = site.audio();
    let mut app = App::new_cpu_preview();
    app.bg_pool.set_max_concurrent(2);
    app.set_viewport_lighting(None, None, Some(false));
    app.select_studio(StudioId::Audio);
    app.open_daw_workspace().unwrap();
    app.import_daw_wav(&audio).unwrap();
    app.save_project_as(&site.project()).unwrap();
    let song = app.daw_workspace().unwrap().save_daw_bytes().unwrap();
    let bytes_at_start = retained_payload_bytes(&app);
    let png = site.file("still.png");
    let wav_dir = site.file("bounce");
    #[cfg(target_os = "linux")]
    let peak = {
        let mut baseline = Peak::default();
        baseline.sample();
        baseline
    };
    #[cfg(not(target_os = "linux"))]
    let peak = "process sampling is Linux only";
    let gates = [occupy(&mut app), occupy(&mut app)];
    let mut frames = Vec::new();
    let mut inputs = Vec::new();
    let now = Instant::now();
    let import = app.start_mesh_import(MeshFormat::Obj, &mesh).unwrap();
    let render = app
        .spawn_background_cpu_render_job(192, 120, 3, Some(png.clone()))
        .unwrap();
    let bounce = app.start_daw_export(&wav_dir).unwrap();
    let mix = live(&mut app, "daw_live_mixdown", "master");
    let terrain = live(&mut app, "geo_live_terrain", "ridge");
    let study = live(
        &mut app,
        "sim_live_msh",
        "study ../../domains/sim/fem/tests/fixtures/l_bracket.msh steel unit=m fix=x_min x_max=0:-250:0",
    );
    let jobs = [import, render, bounce, mix, terrain, study];
    let submit = now.elapsed();
    let queue = app.bg_pool.queued_count();
    assert_eq!(queue, jobs.len());
    assert_eq!(app.bg_pool.running_count(), 2);
    panel(&mut app, Panel::Toggle);
    assert!(app.jobs_panel.is_open());
    let mut peak_assets = bytes_at_start;
    let observed = thread::scope(|scope| {
        let (stop, rx) = mpsc::channel();
        let sample = scope.spawn(|| Peak::observe(&mesh, rx));
        let deadline = Instant::now() + Duration::from_secs(180);
        drop(gates);
        loop {
            for _ in 0..8 {
                for action in [Panel::SelectNext, Panel::SelectPrevious] {
                    let start = Instant::now();
                    panel(&mut app, action);
                    inputs.push(start.elapsed());
                }
            }
            let start = Instant::now();
            app.step_and_render().unwrap();
            frames.push(start.elapsed());
            peak_assets = peak_assets.max(retained_payload_bytes(&app));
            assert!(app.bg_pool.running_count() <= app.bg_pool.max_concurrent());
            let finished = jobs.iter().all(|&id| {
                app.jobs_panel
                    .job(id)
                    .is_some_and(|row| row.status.is_terminal())
            });
            if finished && app.bg_pool.active_count() == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "{:?}", app.jobs_panel.jobs());
        }
        drop(stop);
        sample.join().unwrap()
    });
    assert_eq!(app.bg_pool.queued_count(), 0);
    for id in jobs {
        let worker = app.bg_pool.job_info(id).unwrap();
        assert!(worker.succeeded, "{worker:?}");
        let row = app.jobs_panel.job(id).unwrap();
        assert_eq!(row.status, JobStatus::Completed, "{row:?}");
    }
    panel(&mut app, Panel::Toggle);
    assert_eq!(
        app.imported_dag.as_ref().unwrap().source_tri_count,
        triangles
    );
    let still = fs::read(png).unwrap();
    let hash = asset_db::sha256_hex(&still);
    assert!(
        app.bg_pool
            .job_info(render)
            .unwrap()
            .summary
            .contains(&hash)
    );
    let image = mediaio::png::decode_png_raw(&still, &mediaio::limits::DecodeLimits::standard_4k())
        .unwrap();
    assert_eq!((image.width, image.height), (192, 120));
    assert_eq!(fs::read(wav_dir.join("song.daw")).unwrap(), song);
    let master = fs::read(wav_dir.join("master.wav")).unwrap();
    let (rate, samples) = daw::decode_pcm16_wav(&master).unwrap();
    assert_eq!(rate, 48_000);
    assert!(samples.iter().any(|[l, r]| l != r));
    let files = checked_files(&site, &app);
    for area in ["daw/master/", "geo/ridge/", "msh/study/"] {
        assert!(
            files.iter().any(|(path, _)| path.contains(area)),
            "{files:?}"
        );
    }
    let before_prune = retained_payload_bytes(&app);
    app.bg_pool.prune_finished_to(0);
    assert_eq!(app.bg_pool.total_count(), 0);
    assert_eq!(retained_payload_bytes(&app), before_prune);
    #[cfg(target_os = "linux")]
    {
        let mut after = Peak::default();
        after.sample();
        // Leave one thread for the reader and every pool slot. Compare
        // single-test runs to avoid counting other harness tasks as helpers.
        if let (Some(base), Some(high)) = (peak.threads, observed.threads) {
            let extra = high.saturating_sub(base + 1 + app.bg_pool.max_concurrent());
            eprintln!("peak extra process threads beyond worker slots={extra}");
        }
        eprintln!("after history prune={after:?}");
    }
    app.save_project().unwrap();
    let mut reopened = App::new_cpu_preview();
    reopened.open_project(&site.project()).unwrap();
    assert_eq!(checked_files(&site, &reopened), files);
    assert_eq!(
        reopened.check_project_artifacts().unwrap().intact,
        files.len()
    );
    assert_eq!(
        reopened.daw_workspace().unwrap().save_daw_bytes().unwrap(),
        song
    );
    assert_eq!(
        reopened.imported_dag.as_ref().unwrap().source_tri_count,
        triangles
    );
    distribution("F9 navigation", &mut inputs);
    distribution("F9 frame", &mut frames);
    eprintln!(
        "submission={submit:?} peak_queue={queue} workers=2 baseline={peak:?} observed={observed:?}"
    );
    eprintln!(
        "retained DB payload bytes start={bytes_at_start} peak={peak_assets} after_prune={before_prune}"
    );
    eprintln!(
        "identities mesh={} still={hash} master={} artifacts={files:?}",
        asset_db::sha256_hex(&fs::read(mesh).unwrap()),
        asset_db::sha256_hex(&master)
    );
}

fn worker_done(app: &App, id: u64) {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let info = app.bg_pool.job_info(id).unwrap();
        if info.completed {
            return;
        }
        assert!(Instant::now() < deadline, "{info:?}");
        thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn same_project_reload_releases_queued_payloads_before_the_blocked_worker_returns() {
    let site = Site::new();
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.save_project_as(&site.project()).unwrap();
    let saved = fs::read(site.project()).unwrap();
    let old = live(&mut app, "geo_live_terrain", "ridge");
    worker_done(&app, old);
    assert!(app.bg_pool.job_info(old).unwrap().succeeded);
    app.bg_pool.set_max_concurrent(1);
    let release = occupy(&mut app);
    let (mesh, _) = site.mesh();
    let target = site.file("retired.mp4");
    let import = app.start_mesh_import(MeshFormat::Obj, &mesh).unwrap();
    let movie = app.start_mp4_export(&target, 4).unwrap();
    let study = live(&mut app, "geo_live_terrain", "lower");
    let queued = [import, movie, study].map(|id| app.bg_pool.observe(id).unwrap());
    assert_eq!(app.bg_pool.queued_count(), queued.len());
    assert!(
        app.load_session_from_path(&site.file("missing.bssession"))
            .is_err()
    );
    assert_eq!(app.bg_pool.queued_count(), queued.len());
    let start = Instant::now();
    app.load_session_from_path(&site.project()).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(
        app.bg_pool.queued_count(),
        0,
        "retired work retained in the queue"
    );
    for observer in &queued {
        assert_eq!(
            observer.phase(),
            BackgroundJobPhase::Finished(BackgroundJobOutcome::Cancelled)
        );
    }
    // A new edit owns the status line. The retired jobs may still report
    // their outcome on F9, but must not overwrite this feedback.
    app.cycle_biome();
    let notice = app.mode_status.clone();
    app.step_and_render().unwrap();
    let cleaned = start.elapsed();
    assert_eq!(app.mode_status, notice);
    for id in [import, movie, study] {
        let row = app.jobs_panel.job(id).unwrap();
        assert_eq!(row.status, JobStatus::Cancelled, "{row:?}");
    }
    assert!(matches!(&app.jobs_panel.job(old).unwrap().status,
        JobStatus::Failed(why) if why.contains("discarded")));
    assert!(app.artifact_index().unwrap().is_empty());
    assert!(app.imported_dag.is_none());
    assert!(!target.exists());
    site.clean_project(&saved);
    assert_eq!(app.bg_pool.running_count(), 1);
    drop(release);
    app.bg_pool.join_all();
    assert!(!target.exists());
    let retry = live(&mut app, "geo_live_terrain", "ridge");
    worker_done(&app, retry);
    app.step_and_render().unwrap();
    assert_eq!(checked_files(&site, &app).len(), 4);
    eprintln!(
        "same-path reload through queue release={elapsed:?} through owner cleanup={cleaned:?}"
    );
}

fn media_project(
    site: &Site,
    check: impl Fn(&Path) -> Result<(), String> + Send + Sync + 'static,
) -> App {
    use desktop_studio::project_docs::media_ws;
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let media = &mut app.workspace.interactive.media;
    media.clips.retain(|clip| matches!(clip.id, 1 | 3));
    for clip in &mut media.clips {
        clip.start_sec = 0.0;
        clip.duration_sec = 2.0;
    }
    app.bind_media_clip(3, &site.audio()).unwrap();
    app.open_media_workspace_with(desktop_studio::media_workspace::MediaWorkspaceConfig {
        width: 128,
        height: 72,
        fps: 24,
        sample_rate: 48_000,
        cache_bytes: 1 << 20,
    })
    .unwrap();
    let doc = media_ws::capture(&app).unwrap().unwrap();
    let prepared = media_ws::prepare_with_check(&doc, &site.0, check).unwrap();
    media_ws::install(&mut app, prepared);
    app.select_studio(StudioId::Dcc);
    app.save_project_as(&site.project()).unwrap();
    app
}

#[test]
fn revoked_read_and_worker_panic_free_the_slot_for_a_clean_retry() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let site = Site::new();
    let allowed = Arc::new(AtomicBool::new(true));
    let grant = allowed.clone();
    let mut app = media_project(&site, move |_| {
        if grant.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err("footage read permission revoked".into())
        }
    });
    let saved = fs::read(site.project()).unwrap();
    let before = retained_payload_bytes(&app);
    app.bg_pool.set_max_concurrent(1);
    let hold = occupy(&mut app);
    let panic = app
        .bg_pool
        .spawn_observed_job("panic probe", |_| panic!("worker fault during backlog"))
        .unwrap();
    let denied = live(&mut app, "media_live_delivery", "reel");
    allowed.store(false, Ordering::SeqCst);
    drop(hold);
    worker_done(&app, denied);
    app.step_and_render().unwrap();
    assert_eq!(
        panic.phase(),
        BackgroundJobPhase::Finished(BackgroundJobOutcome::Panicked)
    );
    let row = app.jobs_panel.job(denied).unwrap();
    assert!(
        matches!(&row.status, JobStatus::Failed(why) if why.contains("permission revoked")),
        "{row:?}"
    );
    assert_eq!(retained_payload_bytes(&app), before);
    site.clean_project(&saved);
    allowed.store(true, Ordering::SeqCst);
    let retry = live(&mut app, "media_live_delivery", "reel");
    worker_done(&app, retry);
    app.step_and_render().unwrap();
    assert_eq!(
        app.jobs_panel.job(retry).unwrap().status,
        JobStatus::Completed
    );
    assert_eq!(checked_files(&site, &app).len(), 4);
}

fn gated_media(site: &Site) -> (App, mpsc::Receiver<()>, mpsc::Sender<()>) {
    use std::sync::Mutex;
    let site = Site::new();
    let (entered, reading) = mpsc::channel();
    let (release, hold) = mpsc::channel();
    let hold = Mutex::new(Some(hold));
    let owner = thread::current().id();
    let app = media_project(site, move |_| {
        if thread::current().id() != owner
            && let Some(wait) = hold.lock().unwrap().take()
        {
            entered.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(120)).unwrap();
        }
        Ok(())
    });
    (app, reading, release)
}

#[test]
fn f9_releases_queued_work_immediately_and_running_media_after_the_bound_read() {
    let site = Site::new();
    let (mesh, _) = site.mesh();
    let (mut app, reading, release) = gated_media(&site);
    let saved = fs::read(site.project()).unwrap();
    let baseline = retained_payload_bytes(&app);
    app.bg_pool.set_max_concurrent(1);
    let active = live(&mut app, "media_live_delivery", "reel");
    reading.recv_timeout(Duration::from_secs(120)).unwrap();
    let observer = app.bg_pool.observe(active).unwrap();
    let queued = app.start_mesh_import(MeshFormat::Obj, &mesh).unwrap();
    let waiting = app.bg_pool.observe(queued).unwrap();
    assert_eq!(app.bg_pool.queued_count(), 1);
    panel(&mut app, Panel::Toggle);
    assert!(app.jobs_panel.select_job(queued));
    let queued_start = Instant::now();
    panel(&mut app, Panel::Cancel);
    let queued_elapsed = queued_start.elapsed();
    assert_eq!(app.bg_pool.queued_count(), 0);
    assert_eq!(
        waiting.phase(),
        BackgroundJobPhase::Finished(BackgroundJobOutcome::Cancelled),
    );
    assert!(!observer.cancellation_requested());

    assert!(app.jobs_panel.select_job(active));
    let requested = Instant::now();
    panel(&mut app, Panel::Cancel);
    let action = requested.elapsed();
    assert!(observer.cancellation_requested());
    assert!(!observer.info().completed);
    assert_eq!(app.bg_pool.running_count(), 1);
    assert!(fs::read_dir(site.file("project")).unwrap().count() > 1);
    let unblocked = Instant::now();
    release.send(()).unwrap();
    worker_done(&app, active);
    let worker = unblocked.elapsed();
    app.step_and_render().unwrap();
    let cleanup = requested.elapsed();
    assert_eq!(app.bg_pool.active_count(), 0);
    for id in [queued, active] {
        assert_eq!(app.jobs_panel.job(id).unwrap().status, JobStatus::Cancelled);
    }
    assert!(!observer.info().succeeded);
    assert!(app.mesh_import_job().is_none());
    assert!(app.imported_dag.is_none());
    assert_eq!(retained_payload_bytes(&app), baseline);
    assert!(app.artifact_index().unwrap().is_empty());
    site.clean_project(&saved);
    eprintln!(
        "F9 queued cancel through release={queued_elapsed:?} running action={action:?} read return to worker finish={worker:?} running cancel through owner cleanup={cleanup:?}"
    );
}

#[test]
fn shutdown_during_a_bound_read_releases_staging_only_after_the_reader_returns() {
    let site = Site::new();
    let (mut app, reading, release) = gated_media(&site);
    let saved = fs::read(site.project()).unwrap();
    let job = live(&mut app, "media_live_delivery", "reel");
    let observer = app.bg_pool.observe(job).unwrap();
    reading.recv_timeout(Duration::from_secs(120)).unwrap();
    let root = site.file("project");
    let staged = || fs::read_dir(&root).unwrap().count();
    assert!(staged() > 1);
    let shutdown = Instant::now();
    drop(app);
    let drop_time = shutdown.elapsed();
    assert!(observer.cancellation_requested());
    assert!(staged() > 1, "a writer still owns this staging area");
    release.send(()).unwrap();
    let released = Instant::now();
    while !observer.info().completed || staged() > 1 {
        assert!(
            released.elapsed() < Duration::from_secs(120),
            "{:?}",
            observer.info()
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert!(!observer.info().succeeded);
    site.clean_project(&saved);
    eprintln!(
        "shutdown={drop_time:?} read-release to cleanup={:?} total={:?}",
        released.elapsed(),
        shutdown.elapsed()
    );
}
