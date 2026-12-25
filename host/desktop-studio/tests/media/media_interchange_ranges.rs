//! Source and record time are checked independently of the Studio encoder.
use crate::media_fixture;
use desktop_studio::{
    DesktopStudioApp as App,
    media_workspace::MediaWorkspaceConfig,
    modes_ui::ModeUiAction,
    path_requests::{AuthoringPathKind, PathRequestOutcome},
    studio_shell::StudioId,
};
use media_fixture::{Files, app, frame, split};
use nle::{EdlTrack, TimecodeRate, parse_edl};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const URI: &str = "media://timelines/master.edl";

fn request(edit: &mut App, path: &Path) -> Result<PathRequestOutcome, String> {
    edit.open_path_request(
        AuthoringPathKind::ExportMediaEdl,
        path.display().to_string(),
    );
    edit.submit_path_request()
}

fn written(edit: &mut App, path: &Path) -> Vec<u8> {
    assert!(matches!(
        request(edit, path).unwrap(),
        PathRequestOutcome::Completed { .. }
    ));
    let file = fs::read(path).unwrap();
    assert_eq!(edit.workspace.context.selected_uri.as_deref(), Some(URI));
    assert_eq!(edit.workspace.interactive.media.last_edl_bytes, file.len());
    assert_eq!(
        edit.workspace
            .context
            .doc
            .db
            .get_by_uri(URI)
            .unwrap()
            .payload
            .as_slice(),
        file.as_slice()
    );
    file
}

fn ranges(text: &[u8], fps: u32) -> Vec<(bool, [u64; 4])> {
    let reader = TimecodeRate::from_integer_fps(fps).unwrap();
    let document = parse_edl(std::str::from_utf8(text).unwrap(), reader).unwrap();
    let mut rows: Vec<_> = document
        .events
        .iter()
        .map(|event| {
            let times = [event.src_in, event.src_out, event.rec_in, event.rec_out];
            (
                matches!(event.track, EdlTrack::Video),
                times.map(|time| time.to_frame_index().unwrap()),
            )
        })
        .collect();
    rows.sort_unstable();
    rows
}

fn sequence(files: &Files, fps: u32) -> (App, PathBuf, Vec<[i16; 2]>) {
    let mut edit = app();
    let video = files.picture(83, fps);
    let (audio, pcm) = files.wave();
    // Stereo at the first and last tenth of the second clip. Real file
    // samples on both sides of the last cut detect applying source-in twice.
    let mut samples = vec![[0i16; 2]; 72_000];
    samples[24_000..28_800].copy_from_slice(&pcm);
    samples[67_200..].copy_from_slice(&pcm);
    fs::write(
        &audio,
        mediaio::encode_pcm16_stereo_wav_bytes(48_000, samples.as_flattened()),
    )
    .unwrap();
    for clip in &mut edit.workspace.interactive.media.clips {
        clip.duration_sec = 1.5;
    }
    edit.open_media_workspace_with(MediaWorkspaceConfig {
        width: 128,
        height: 72,
        fps,
        sample_rate: 48_000,
        cache_bytes: 1 << 20,
    })
    .unwrap();
    edit.bind_media_clip(1, &video).unwrap();
    edit.bind_media_clip(3, &audio).unwrap();
    let whole = edit
        .media_workspace()
        .unwrap()
        .mixer()
        .unwrap()
        .mix_pcm16(0, 72_000)
        .0;
    split(&mut edit, 0.5);
    edit.workspace.interactive.media.selected_clip_idx = 2;
    split(&mut edit, 0.5);
    (edit, video, whole)
}

fn expected(fps: u32) -> Vec<(bool, [u64; 4])> {
    let cut = u64::from(fps / 2);
    let end = 3 * cut;
    vec![
        (false, [0, cut, 0, cut]),
        (false, [cut, end, cut, end]),
        (true, [0, cut, 0, cut]),
        (true, [cut, end, cut, end]),
    ]
}

fn artifact(edit: &App, dir: &Path, extension: &str) -> Vec<u8> {
    let index = edit.artifact_index().unwrap();
    let mut items = index.records().filter(|r| {
        Path::new(r.path())
            .extension()
            .is_some_and(|e| e == extension)
    });
    let item = items.next().unwrap();
    assert!(items.next().is_none());
    let bytes = fs::read(dir.join(item.path())).unwrap();
    assert_eq!(
        bytes.as_slice(),
        edit.workspace
            .context
            .doc
            .db
            .get_by_uri(item.uri())
            .unwrap()
            .payload
            .as_slice()
    );
    bytes
}

#[test]
fn source_ranges_agree_at_24_and_30_fps_through_cold_open_and_live_delivery() {
    for fps in [24u32, 30] {
        let files = Files::new();
        let (mut edit, _, whole) = sequence(&files, fps);
        let cut = (fps / 2) as u8;
        for n in [cut - 1, cut, cut + 1, 3 * cut - 1] {
            frame(&mut edit, 83, n, fps);
        }
        let project = files.0.join("cut.bssession");
        edit.save_project_as(&project).unwrap();
        drop(edit);
        let mut edit = App::new_cpu_preview();
        edit.open_project(&project).unwrap();
        edit.select_studio(StudioId::Media);
        frame(&mut edit, 83, 3 * cut - 1, fps);
        let file = written(&mut edit, &files.0.join("edit.edl"));
        assert_eq!(ranges(&file, fps), expected(fps));
        let ws = edit.media_workspace().unwrap();
        let mut spans: Vec<_> = ws
            .edit()
            .state()
            .clips
            .values()
            .map(|c| (c.start_tick, c.source_in_tick, c.duration_ticks))
            .collect();
        spans.sort_unstable();
        assert_eq!(
            spans,
            [
                (0, 0, 24000),
                (0, 0, 24000),
                (24000, 24000, 48000),
                (24000, 24000, 48000)
            ]
        );
        let joined = ws.mixer().unwrap().mix_pcm16(0, 72_001).0;
        assert_eq!(&joined[..23_520], &whole[..23_520]);
        assert_eq!(&joined[24_480..72_000], &whole[24_480..]);
        assert_eq!(joined[72_000], [0, 0]);
        assert!(joined[67_200..72_000].iter().any(|[l, r]| l != r));
        edit.run_script_text("media_live_delivery edited").unwrap();
        let live = artifact(&edit, &files.0, "edl");
        assert_eq!(ranges(&live, fps), expected(fps));
        let (rate, wave) = daw::decode_pcm16_wav(&artifact(&edit, &files.0, "wav")).unwrap();
        assert_eq!((rate, wave.len()), (48_000, 72_000));
        assert!(
            wave[1_000..23_000]
                .iter()
                .all(|[l, r]| l.unsigned_abs() <= 2 && r.unsigned_abs() <= 2)
        );
        for begin in [24_480, 67_200] {
            for channel in 0..2 {
                let got = &wave[begin..begin + 3_800];
                let reference = &whole[begin..begin + 3_800];
                let mut dot = 0.;
                let mut x2 = 0.;
                let mut y2 = 0.;
                for (x, y) in got.iter().zip(reference) {
                    let (x, y) = (f64::from(x[channel]), f64::from(y[channel]));
                    dot += x * y;
                    x2 += x * x;
                    y2 += y * y;
                }
                assert!(
                    dot / (x2 * y2).sqrt() > 0.995,
                    "{fps} fps window {begin} channel {channel}"
                );
            }
        }
    }
}

#[test]
fn scratch_and_file_export_the_same_offline_edit_only_after_a_successful_write() {
    let Some(root) = std::env::var_os("FORGE_BOUND_EDL_SCRATCH") else {
        let files = Files::new();
        let output = Command::new(std::env::current_exe().unwrap())
            .env("FORGE_BOUND_EDL_SCRATCH", &files.0)
            .env("FORGE_SCRATCH_DIR", &files.0)
            .args([
                "--exact",
                &crate::child_test::exact(
                    module_path!(),
                    "scratch_and_file_export_the_same_offline_edit_only_after_a_successful_write",
                ),
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(files.0.join("media-master.edl").is_file());
        return;
    };
    let root = PathBuf::from(root);
    let files = Files::new();
    let (mut edit, video, _) = sequence(&files, 30);
    let path = root.join("media-master.edl");
    let prior = written(&mut edit, &files.0.join("before.edl"));
    let before = edit
        .workspace
        .context
        .doc
        .db
        .get_by_uri(URI)
        .unwrap()
        .clone();
    edit.bind_media_clip(5, &video).unwrap();
    edit.workspace.interactive.media.selected_clip_idx = 1;
    split(&mut edit, 1.);
    let absent = files.0.join("absent.mkv");
    fs::rename(&video, &absent).unwrap();
    edit.workspace.context.selected_uri = Some("asset://keep".into());
    fs::create_dir(&path).unwrap();
    assert!(
        edit.execute_mode_ui_action(ModeUiAction::MediaExportEdl)
            .is_err()
    );
    assert_eq!(
        edit.workspace.context.selected_uri.as_deref(),
        Some("asset://keep")
    );
    assert_eq!(edit.workspace.interactive.media.last_edl_bytes, prior.len());
    assert_eq!(edit.workspace.context.doc.db.get_by_uri(URI), Some(&before));
    fs::remove_dir(&path).unwrap();
    edit.execute_mode_ui_action(ModeUiAction::MediaExportEdl)
        .unwrap();
    let scratch = fs::read(&path).unwrap();
    assert_eq!(
        edit.workspace
            .context
            .doc
            .db
            .get_by_uri(URI)
            .unwrap()
            .payload
            .as_slice(),
        scratch.as_slice()
    );
    assert_eq!(scratch, written(&mut edit, &files.0.join("offline.edl")));
    assert_ne!(scratch, prior);
    let mut video_ranges: Vec<_> = ranges(&scratch, 30)
        .into_iter()
        .filter_map(|(v, t)| v.then_some(t))
        .collect();
    video_ranges.sort_by_key(|t| t[2]);
    assert_eq!(
        video_ranges,
        [[0, 15, 0, 15], [0, 15, 15, 30], [15, 30, 30, 45]]
    );
    fs::rename(&absent, &video).unwrap();
    edit.workspace.interactive.media.scrub_to(1.);
    let f = edit.media_workspace_frame().unwrap();
    let px = f.rgba[((f.height / 2) * f.width + f.width / 2) as usize];
    for (v, expected) in px[..3].iter().zip([83, 90, 160]) {
        assert!(v.abs_diff(expected) <= 3, "{px:?}");
    }
}
