//! GAP2-06a: streaming NLE sequence through compositor grade + native OCIO display
//! transform + Unicode MotionComp title, and non-blocking background export while
//! the Studio keeps ticking.

mod scratch;

use color::{ColorPipelineSpec, ocio::WorkingSpace};
use compositor::{ColorWheelsGrade, ImageRgba, apply_color_grade, decode_png};
use desktop_studio::{
    DesktopStudioApp as App,
    media_workspace::{
        GeneratedReel, GeneratedSource, MediaWorkspace, MediaWorkspaceConfig, srgb_display,
    },
    studio_shell::StudioId,
    viewport::VIEWPORT_RECT,
};
use motion_graphics::{
    LayerContent, MotionComp, MotionLayer, ShapedTextStyle, Transform2D, alpha_over_rgba8,
};
use nle::{Fade, FadeCurve, FrameSource, NleTimeline, StereoF32};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};
use text::font::FontFace;

const CONFIG: MediaWorkspaceConfig = MediaWorkspaceConfig {
    width: 320,
    height: 180,
    fps: 24,
    sample_rate: 48_000,
    cache_bytes: 8 << 20,
};
const STEP: u64 = 2_000;
const TITLE: &str = "Broadsword — שלום سلام";

fn fonts() -> Vec<FontFace> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../platform/text/tests/fonts");
    ["latin_regular.ttf", "hebrew.ttf", "arabic.ttf"]
        .iter()
        .map(|f| FontFace::from_file(&dir.join(f)).expect("bundled test font"))
        .collect()
}

fn title_comp(w: usize, h: usize) -> MotionComp {
    let mut comp = MotionComp::new(w, h, 4096, 8, 256, 1.5).unwrap();
    for f in fonts() {
        comp.add_font(f);
    }
    comp.add_layer(MotionLayer {
        id: 0,
        parent: None,
        transform: Transform2D {
            tx: 12.0,
            ty: h as f64 * 0.6,
            ..Transform2D::default()
        },
        tx_expr: None,
        ty_expr: None,
        content: LayerContent::ShapedText {
            style: ShapedTextStyle::new(TITLE, 26.0, [255, 244, 220, 255]),
            opacity: 1.0,
        },
    })
    .unwrap();
    comp
}

fn grade() -> ColorWheelsGrade {
    ColorWheelsGrade {
        lift: [0.01, 0.0, 0.02],
        gamma: [1.1, 1.0, 0.95],
        gain: [1.05, 1.0, 0.9],
        saturation: 0.85,
        exposure_stops: 0.4,
    }
}

fn ocio() -> ColorPipelineSpec {
    ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb)
}

fn tone(hz: f32, secs: u64) -> Arc<[StereoF32]> {
    Arc::from(
        (0..secs * 48_000)
            .map(|i| {
                let v = (std::f32::consts::TAU * hz * i as f32 / 48_000.0).sin() * 0.4;
                [v, v]
            })
            .collect::<Vec<_>>(),
    )
}

/// Two shots with a six-frame dissolve; two audio tracks with an equal-power crossfade.
fn sequence() -> (MediaWorkspace, GeneratedSource) {
    let mut edit = NleTimeline::new(48_000, 24, 8, 16);
    let v1 = edit.add_track("V1").unwrap();
    let a1 = edit.add_track("A1").unwrap();
    let a2 = edit.add_track("A2").unwrap();
    edit.add_clip(v1, 1, 0, 36 * STEP, 0, 72 * STEP).unwrap();
    let shot2 = edit
        .add_clip(v1, 2, 36 * STEP, 36 * STEP, 0, 72 * STEP)
        .unwrap();
    edit.set_dissolve(shot2, 6).unwrap();
    let music = edit.add_clip(a1, 10, 0, 48 * STEP, 0, 3 * 48_000).unwrap();
    let voice = edit
        .add_clip(a2, 11, 24 * STEP, 48 * STEP, 0, 3 * 48_000)
        .unwrap();
    let mut source = GeneratedSource::default();
    source.insert(
        1,
        GeneratedReel {
            frames: 72,
            top: [200, 80, 40],
            bottom: [20, 30, 90],
        },
    );
    source.insert(
        2,
        GeneratedReel {
            frames: 72,
            top: [30, 160, 120],
            bottom: [240, 220, 60],
        },
    );
    let mut ws = MediaWorkspace::new(CONFIG, edit, source.clone()).unwrap();
    let x = 24 * 2_000;
    let mut fades = BTreeMap::new();
    fades.insert(music, (Fade::NONE, Fade::new(x, FadeCurve::EqualPower)));
    fades.insert(voice, (Fade::new(x, FadeCurve::EqualPower), Fade::NONE));
    let sources = [(10, tone(220.0, 3)), (11, tone(330.0, 3))].into();
    ws.set_audio(sources, fades, [(music, -3.0), (voice, -3.0)].into())
        .unwrap();
    (ws, source)
}

/// Independent reference: decode, linearise, grade, then the OCIO pipeline itself.
fn expected_background(
    ws: &MediaWorkspace,
    source: &mut GeneratedSource,
    index: u64,
) -> Vec<[u8; 4]> {
    let mix = ws
        .edit()
        .resolve_mix_at_tick(
            index * STEP,
            nle::ResolutionTier::Full4K,
            (320, 180),
            (160, 90),
        )
        .unwrap();
    let mut rgba = source
        .decode(mix.incoming.asset_id, mix.incoming.source_frame, 320, 180)
        .unwrap();
    if let Some(old) = &mix.outgoing {
        let out = source
            .decode(old.asset_id, old.source_frame, 320, 180)
            .unwrap();
        rgba = nle::dissolve_srgb8(&out, &rgba, mix.incoming_weight as f32);
    }
    let linear = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let l = |v: u8| color::linear::srgb_to_linear_f32(f32::from(v) / 255.0);
            [l(p[0]), l(p[1]), l(p[2]), f32::from(p[3]) / 255.0]
        })
        .collect();
    let img = ImageRgba::from_pixels(320, 180, 4096, linear).unwrap();
    let graded = apply_color_grade(&img, &grade());
    let pipeline = ocio().build().expect("staged native OCIO bridge must load");
    assert!(pipeline.is_ocio_native());
    pipeline
        .transform_to_rgba8(320, 180, &graded.pixels)
        .unwrap()
}

#[test]
fn nle_sequence_composites_ocio_grade_and_unicode_title() {
    let (mut ws, mut source) = sequence();
    ws.set_grade(grade()).unwrap();
    ws.set_display(ocio()).unwrap();
    let comp = title_comp(320, 180);
    ws.set_title(comp.clone(), 0.5).unwrap();
    assert_eq!(ws.frame_count(), 72);

    // Before the title (frame 6 = 0.25 s): exactly the graded OCIO picture.
    let f = ws.render_frame(6).unwrap();
    assert_eq!(f.rgba, expected_background(&ws, &mut source, 6));

    // Title on screen (frame 30 = 1.25 s): alpha-over of the shaped Unicode title.
    let f = ws.render_frame(30).unwrap();
    let bg = expected_background(&ws, &mut source, 30);
    let overlay = comp
        .render_overlay_premultiplied(30.0 / 24.0 - 0.5)
        .unwrap();
    let covered = overlay.iter().filter(|p| p[3] > 0).count();
    assert!(covered > 500, "title glyphs cover {covered} pixels");
    assert_eq!(f.rgba, alpha_over_rgba8(&bg, &overlay).unwrap());
    assert_ne!(f.rgba, bg);

    // Dissolve frame (frame 38): both shots contribute, through the same grade.
    let f = ws.render_frame(38).unwrap();
    assert_eq!(f.rgba.len(), 320 * 180);
    let mix = ws
        .edit()
        .resolve_mix_at_tick(
            38 * STEP,
            nle::ResolutionTier::Full4K,
            (320, 180),
            (160, 90),
        )
        .unwrap();
    assert!(mix.outgoing.is_some());
    let bg = expected_background(&ws, &mut source, 38);
    let overlay = comp
        .render_overlay_premultiplied(38.0 / 24.0 - 0.5)
        .unwrap();
    assert_eq!(f.rgba, alpha_over_rgba8(&bg, &overlay).unwrap());

    // After the title ends (frame 60 = 2.5 s) the picture is clean again.
    let f = ws.render_frame(60).unwrap();
    assert_eq!(f.rgba, expected_background(&ws, &mut source, 60));

    // The native OCIO display differs from the plain sRGB view of the same grade.
    let native = ws.render_frame(6).unwrap();
    ws.set_display(srgb_display()).unwrap();
    let plain = ws.render_frame(6).unwrap();
    assert_ne!(native.hash, plain.hash);
    // Streamed source frames are cached; re-rendering hits the cache.
    assert!(ws.preview().stats().hits > 0);
    assert!(ws.preview().stats().resident_bytes <= CONFIG.cache_bytes);

    // Mix: equal-power crossfade, no clipping or NaN.
    let mixer = ws.mixer().unwrap();
    let (_, stats) = mixer.mix_pcm16(0, 72 * 2_000);
    assert_eq!(stats.non_finite, 0);
    assert_eq!(stats.clipped, 0);
    assert!(stats.peak > 0.2 && stats.peak < 1.0);

    // Bad configuration is rejected up front.
    assert!(ws.set_title(title_comp(160, 90), 0.0).is_err());
    let edit = NleTimeline::new(48_000, 30, 2, 2);
    assert!(MediaWorkspace::new(CONFIG, edit, GeneratedSource::default()).is_err());
}

fn scratch_dir() -> PathBuf {
    scratch::create_dir(foundation::native::resolve_scratch_dir(None), "media-ws")
}

fn media_app() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app.open_media_workspace_with(CONFIG).unwrap();
    let ws = app.media_workspace_mut().unwrap();
    ws.set_grade(grade()).unwrap();
    ws.set_display(ocio()).unwrap();
    ws.set_title(title_comp(320, 180), 1.0).unwrap();
    app
}

#[test]
fn background_export_does_not_block_studio_ticks() {
    let mut app = media_app();
    let frames = app.media_workspace_mut().unwrap().frame_count();
    assert!(frames > 200, "default Media edit spans {frames} frames");

    // Live preview follows the playhead and the edit list.
    app.workspace.interactive.media.scrub_to(2.0);
    let live = app.media_workspace_frame().unwrap().clone();
    assert_eq!(live.index, 48);
    app.step_and_render().unwrap();

    let root = scratch_dir();
    let dest = root.join("reel");
    let job = app.start_media_workspace_export(&dest).unwrap();
    assert!(
        app.start_media_workspace_export(&root.join("again"))
            .is_err()
    );
    assert!(app.close_media_workspace().is_err());

    // Keep driving the Studio: transport plays, frames render, progress is visible.
    app.workspace.interactive.media.playing = true;
    let start_playhead = app.workspace.interactive.media.playhead_sec;
    let mut ticks = 0u32;
    let mut mid_progress = false;
    // Completion is observed through the workspace's own state: the export stays
    // owned (and its pool job registered) until a tick's poll collects the outcome
    // and reaps the job, so the pool is only queried while the job is still live.
    let mut last_seen = None;
    loop {
        assert_eq!(app.media_workspace_export_job(), Some(job));
        let before = app
            .bg_pool
            .job_info(job)
            .expect("job registered until reaped");
        app.step_and_render().unwrap();
        ticks += 1;
        if !before.completed && before.progress > 0.0 && before.progress < 0.95 {
            mid_progress = true;
        }
        last_seen = Some(before);
        if app.media_workspace_export_job().is_none() {
            break;
        }
        assert!(ticks < 1_000_000);
    }
    assert!(
        app.poll_media_workspace_export().is_none(),
        "step_and_render already collected the export"
    );
    assert!(
        app.mode_status.starts_with("Exported"),
        "{}",
        app.mode_status
    );
    // If the pool flagged completion before the poll reaped the job, it was a success.
    if let Some(info) = last_seen.filter(|i| i.completed) {
        assert!(info.succeeded, "{}", info.summary);
    }
    assert!(ticks >= 3, "only {ticks} Studio ticks ran during export");
    assert!(
        mid_progress,
        "never observed export progress from the UI thread"
    );
    assert!(app.workspace.interactive.media.playhead_sec != start_playhead);
    // Collecting the outcome reaps and joins the finished worker.
    assert!(app.bg_pool.job_info(job).is_none(), "export job not reaped");
    assert_eq!(app.bg_pool.total_count(), 0);

    // Published output: every frame, the mix and a manifest; no staging residue.
    let pngs = fs::read_dir(&dest)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "png")
        })
        .count() as u64;
    assert_eq!(pngs, frames);
    let manifest = fs::read_to_string(dest.join("manifest.txt")).unwrap();
    assert!(manifest.contains(&format!("frames {frames}")));
    assert!(manifest.contains("audio_clipped 0"), "{manifest}");
    let wav = fs::read(dest.join("mix.wav")).unwrap();
    assert_eq!(wav.len(), 44 + frames as usize * 2_000 * 4);
    let residue: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n != "reel")
        .collect();
    assert!(residue.is_empty(), "{residue:?}");

    // Export is the same picture as the live preview.
    let (w, h, png) = decode_png(&fs::read(dest.join("frame_00048.png")).unwrap()).unwrap();
    assert_eq!((w, h), (320, 180));
    assert_eq!(png, live.rgba);
    let hash_line = format!("frame_00048.png {:016x}", live.hash);
    assert!(manifest.contains(&hash_line));
    // Title frames carry the overlay in the export too.
    let titled = app.media_workspace_mut().unwrap().render_frame(36).unwrap();
    let (_, _, png) = decode_png(&fs::read(dest.join("frame_00036.png")).unwrap()).unwrap();
    assert_eq!(png, titled.rgba);

    // Existing destinations are refused; editing the clip list rebuilds the preview.
    assert!(app.start_media_workspace_export(&dest).is_err());
    app.workspace.interactive.media.playing = false;
    app.workspace.interactive.media.scrub_to(3.0);
    let before = app.media_workspace_frame().unwrap().clone();
    assert_eq!(before.index, 72);
    app.workspace.interactive.media.selected_clip_idx = 0;
    app.workspace.interactive.media.trim_selected(-2.0);
    // The first shot now ends at 2.5 s, so 3.0 s falls in a gap: graded black, one flat colour.
    let after = app.media_workspace_frame().unwrap().clone();
    assert_eq!(after.index, 72);
    assert_ne!(before.hash, after.hash);
    assert!(
        after.rgba.iter().all(|p| *p == after.rgba[0]),
        "gap is flat"
    );
    app.close_media_workspace().unwrap();
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn cancelled_export_leaves_no_output() {
    let mut app = media_app();
    let root = scratch_dir();
    let dest = root.join("cancelled");
    let job = app.start_media_workspace_export(&dest).unwrap();
    // Cancel only once staging has real files in it, so cleanup is exercised.
    let staged = |root: &Path| {
        fs::read_dir(root)
            .unwrap()
            .filter_map(|e| fs::read_dir(e.unwrap().path()).ok())
            .map(Iterator::count)
            .sum::<usize>()
    };
    let started = std::time::Instant::now();
    while staged(&root) == 0 || app.bg_pool.job_info(job).unwrap().progress <= 0.0 {
        assert!(
            !app.bg_pool.job_info(job).unwrap().completed,
            "finished before cancel"
        );
        assert!(
            started.elapsed().as_secs() < 120,
            "export never staged a frame"
        );
        std::thread::yield_now();
    }
    let handle = app.bg_pool.take_job(job).expect("pool owns the export");
    handle.request_cancel();
    let info = handle.wait();
    assert!(info.completed && !info.succeeded);
    assert!(info.summary.contains("cancelled"), "{}", info.summary);
    let outcome = app
        .poll_media_workspace_export()
        .expect("outcome published");
    assert!(outcome.is_err());
    assert!(app.mode_status.contains("cancelled"));
    assert!(!dest.exists());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0, "staging removed");
    fs::remove_dir_all(&root).unwrap();
}

#[cfg(unix)]
#[test]
fn symlinked_export_destinations_are_refused_without_writing() {
    use std::os::unix::fs::symlink;
    let mut app = media_app();
    let root = scratch_dir();
    let victim = root.join("victim");
    fs::create_dir(&victim).unwrap();
    let live = root.join("live-link");
    symlink(&victim, &live).unwrap();
    let dangling = root.join("dangling-link");
    symlink(root.join("missing"), &dangling).unwrap();
    for dest in [&live, &dangling] {
        let e = app.start_media_workspace_export(dest).unwrap_err();
        assert!(e.contains("new export directory"), "{e}");
    }
    assert_eq!(app.bg_pool.total_count(), 0, "no job spawned");
    assert!(fs::read_dir(&victim).unwrap().next().is_none());
    assert!(!root.join("missing").exists());
    let mut left: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["dangling-link", "live-link", "victim"]);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn editing_the_workspace_while_paused_refreshes_the_preview() {
    let mut app = media_app();
    app.workspace.interactive.media.scrub_to(2.0);
    let before = app.media_workspace_frame().unwrap().clone();
    let ws = app.media_workspace_mut().unwrap();
    ws.set_grade(ColorWheelsGrade::default()).unwrap();
    let expected = ws.render_frame(before.index).unwrap();
    let after = app.media_workspace_frame().unwrap().clone();
    assert_eq!(after.index, before.index);
    assert_ne!(after.hash, before.hash, "stale pre-edit frame served");
    assert_eq!(after, expected);
}

#[test]
fn zero_fps_workspace_is_refused() {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    let config = MediaWorkspaceConfig { fps: 0, ..CONFIG };
    assert!(app.open_media_workspace_with(config).is_err());
}

#[test]
fn oversized_workspace_preview_stays_inside_the_viewport() {
    let render = |config: MediaWorkspaceConfig| {
        let mut app = App::new_cpu_preview();
        app.select_studio(StudioId::Media);
        app.open_media_workspace_with(config).unwrap();
        app.step_and_render().unwrap();
        let fb = app.framebuffer();
        (fb.width(), fb.pixels().to_vec())
    };
    let (vx, vy, vw, vh) = VIEWPORT_RECT;
    let (w, fits) = render(CONFIG);
    let big = MediaWorkspaceConfig {
        width: 1600,
        height: 1000,
        ..CONFIG
    };
    let (_, oversized) = render(big);
    let inside = |i: usize| {
        let (x, y) = ((i % w) as i32, (i / w) as i32);
        (vx..vx + vw).contains(&x) && (vy..vy + vh).contains(&y)
    };
    let mut viewport_differs = false;
    for (i, (a, b)) in fits.iter().zip(&oversized).enumerate() {
        if inside(i) {
            viewport_differs |= a != b;
        } else {
            assert_eq!(a, b, "chrome pixel {i} overwritten");
        }
    }
    assert!(viewport_differs, "oversized preview not drawn");
}
