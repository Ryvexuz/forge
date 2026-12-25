//! W16-C: Media clips bound to real video and audio files.
//!
//! The footage is written here with mediaio's own encoder, so the colour of
//! every frame is known. Where the FFmpeg libraries are not installed, the
//! decoding tests check instead that binding says so.

use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App,
    media_import::FootageError,
    media_workspace::{MediaFrame, MediaWorkspaceConfig},
    project_docs::media_ws,
    studio_shell::StudioId,
};
use mediaio::{
    audio::{AudioBuffer, AudioSampleFormat},
    codec::{
        AudioCodec, AudioStreamConfig, CodecRegistry, ColorMetadata, Rational, VideoCodec,
        VideoStreamConfig,
    },
    ffmpeg_native::FfmpegNative,
    pipeline::MediaStreamWriter,
    video::VideoFrame,
    yuv::rgb_to_yuv_bt709_limited,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const CONFIG: MediaWorkspaceConfig = MediaWorkspaceConfig {
    width: 128,
    height: 72,
    fps: 24,
    sample_rate: 48_000,
    cache_bytes: 1 << 20,
};
/// Default Media clips: 1 and 2 are video, 3 and 4 are audio.
const INTRO: u32 = 1;
const TERRAIN: u32 = 2;
const MUSIC: u32 = 3;
const TERRAIN_START_SEC: f32 = 4.5;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), name))
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn app() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Media);
    app
}

fn frame_at(app: &mut App, sec: f32) -> MediaFrame {
    app.workspace.interactive.media.scrub_to(sec);
    app.media_workspace_frame().expect("frame").clone()
}

fn centre(frame: &MediaFrame) -> [u8; 3] {
    let i = (frame.height / 2 * frame.width + frame.width / 2) as usize;
    let [r, g, b, a] = frame.rgba[i];
    assert_eq!(a, 255);
    [r, g, b]
}

#[track_caller]
fn assert_colour(app: &mut App, sec: f32, want: [u8; 3]) {
    let got = centre(&frame_at(app, sec));
    assert!(
        got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 3),
        "at {sec} s: got {got:?}, want {want:?}"
    );
}

/// The colour of source frame `i`. Neighbouring frames differ by 4 or more.
fn colour(i: u32) -> [u8; 3] {
    [
        30 + (i * 4) as u8,
        220 - (i * 4) as u8,
        40 + (i % 8 * 20) as u8,
    ]
}

/// `None` if FFmpeg is not installed, after checking that binding says so.
fn ffmpeg_or_clear_error(dir: &Dir) -> Option<()> {
    let Err(e) = FfmpegNative::global() else {
        return Some(());
    };
    eprintln!("FFmpeg is not installed ({e}); checking the error message only");
    let path = dir.file("any.mkv");
    fs::write(&path, b"footage").unwrap();
    let error = app().bind_media_clip(INTRO, &path).unwrap_err();
    assert!(error.contains("FFmpeg is unavailable"), "{error}");
    None
}

/// Lossless FFV1 footage with one flat [`colour`] per frame.
fn write_video(path: &Path, fps: u32, frames: u32) {
    let (w, h) = (128, 72);
    let mut config = VideoStreamConfig::encode(VideoCodec::Ffv1, w, h, fps);
    config.time_base = Rational::new(1, fps as i32);
    config.color = Some(ColorMetadata {
        primaries: Some(1),
        transfer: Some(1),
        matrix: Some(1),
        full_range: Some(false),
    });
    let registry = CodecRegistry::royalty_free_only();
    let mut writer = MediaStreamWriter::create_with_registry(
        &registry,
        path,
        Some("matroska"),
        Some(&config),
        None,
    )
    .expect("video writer");
    for i in 0..frames {
        let [r, g, b] = colour(i);
        let (y, u, v) = rgb_to_yuv_bt709_limited(r, g, b);
        writer
            .write_video_frame(&VideoFrame {
                width: w,
                height: h,
                y: vec![y; (w * h) as usize],
                u: vec![u; (w * h / 4) as usize],
                v: vec![v; (w * h / 4) as usize],
                pts: i64::from(i),
            })
            .expect("write frame");
    }
    writer.finish().expect("finish video");
}

/// Two seconds of stereo at `rate` Hz: a steady level that flips sign at 1 s.
fn write_audio(path: &Path, rate: u32) {
    let config = AudioStreamConfig::encode(AudioCodec::Flac, rate, 2, AudioSampleFormat::I16);
    let registry = CodecRegistry::royalty_free_only();
    let mut writer = MediaStreamWriter::create_with_registry(
        &registry,
        path,
        Some("matroska"),
        None,
        Some(&config),
    )
    .expect("audio writer");
    let data = (0..rate * 2)
        .flat_map(|i| {
            if i < rate {
                [8_000i16, 4_000]
            } else {
                [-8_000, -4_000]
            }
        })
        .flat_map(i16::to_le_bytes)
        .collect();
    writer
        .write_audio(&AudioBuffer {
            sample_rate: rate,
            channels: 2,
            format: AudioSampleFormat::I16,
            data,
        })
        .expect("write audio");
    writer.finish().expect("finish audio");
}

#[test]
fn bound_clip_shows_the_files_colours_at_the_right_times() {
    let dir = Dir::new("media-import-colours");
    let Some(()) = ffmpeg_or_clear_error(&dir) else {
        return;
    };
    let file = dir.file("shot.mkv");
    write_video(&file, 24, 48);
    let mut app = app();
    app.open_media_workspace_with(CONFIG).unwrap();
    let info = app.bind_media_clip(TERRAIN, &file).unwrap();
    assert_eq!((info.codec, info.size), ("ffv1", Some((128, 72))));
    assert!((info.duration_sec.unwrap() - 2.0).abs() < 0.05, "{info:?}");

    // Forwards, a jump, and backwards.
    for i in [0, 1, 2, 3, 23, 24, 47, 10, 9, 0] {
        assert_colour(&mut app, TERRAIN_START_SEC + i as f32 / 24.0, colour(i));
    }
    // The clip is longer than the file, so the last picture stays up.
    assert_colour(&mut app, 10.0, colour(47));

    // Half the frame rate: each source frame is on screen for two.
    let slow = dir.file("slow.mkv");
    write_video(&slow, 12, 24);
    app.bind_media_clip(TERRAIN, &slow).unwrap();
    for i in [0, 1, 2, 3, 30, 31, 46, 47] {
        assert_colour(&mut app, TERRAIN_START_SEC + i as f32 / 24.0, colour(i / 2));
    }
}

#[test]
fn unbound_clips_keep_generated_content() {
    let dir = Dir::new("media-import-unbound");
    let mut plain = app();
    plain.open_media_workspace_with(CONFIG).unwrap();
    let want = [1.0, 5.0].map(|sec| frame_at(&mut plain, sec));
    let want_mix = plain.media_workspace().unwrap().mixer().unwrap();

    let Some(()) = ffmpeg_or_clear_error(&dir) else {
        return;
    };
    let file = dir.file("shot.mkv");
    write_video(&file, 24, 24);
    let mut app = app();
    app.open_media_workspace_with(CONFIG).unwrap();
    app.bind_media_clip(TERRAIN, &file).unwrap();
    assert_eq!(frame_at(&mut app, 1.0), want[0], "unbound video clip");
    assert_ne!(frame_at(&mut app, 5.0), want[1], "bound video clip");
    let mix = app.media_workspace().unwrap().mixer().unwrap();
    assert_eq!(mix.mix_pcm16(0, 48_000).0, want_mix.mix_pcm16(0, 48_000).0);

    // Unbinding brings the generated picture back.
    assert!(app.unbind_media_clip(TERRAIN).unwrap());
    assert!(!app.unbind_media_clip(TERRAIN).unwrap());
    assert_eq!(frame_at(&mut app, 5.0), want[1]);
}

#[test]
fn bound_audio_is_resampled_and_stays_in_time() {
    let dir = Dir::new("media-import-audio");
    let Some(()) = ffmpeg_or_clear_error(&dir) else {
        return;
    };
    for rate in [48_000, 44_100] {
        let file = dir.file(&format!("{rate}.mka"));
        write_audio(&file, rate);
        let mut app = app();
        app.open_media_workspace_with(CONFIG).unwrap();
        let info = app.bind_media_clip(MUSIC, &file).unwrap();
        assert_eq!((info.codec, info.sample_rate), ("flac", Some(rate)));
        let mixer = app.media_workspace().unwrap().mixer().unwrap();
        // The music clip plays at -4 dB.
        let gain = 10f32.powf(-4.0 / 20.0);
        for (sample, level) in [(24_000, 8_000.0), (47_900, 8_000.0), (48_100, -8_000.0)] {
            let [l, r] = mixer.mix_pcm16(sample, 1).0[0];
            assert!(
                (f32::from(l) - level * gain).abs() < 40.0,
                "{rate} {sample}: {l}"
            );
            assert!(
                (f32::from(r) - level * gain / 2.0).abs() < 40.0,
                "{rate} {sample}: {r}"
            );
        }
        assert_eq!(
            mixer.mix_pcm16(100_000, 1).0[0],
            [0, 0],
            "silent past the end"
        );
    }
}

#[test]
fn missing_file_is_reported_and_picked_up_again() {
    let dir = Dir::new("media-import-missing");
    let nowhere = dir.file("nowhere.mkv");
    let error = app().bind_media_clip(INTRO, &nowhere).unwrap_err();
    assert!(error.contains("Missing media file"), "{error}");

    let Some(()) = ffmpeg_or_clear_error(&dir) else {
        return;
    };
    let (video, audio) = (dir.file("shot.mkv"), dir.file("music.mka"));
    write_video(&video, 24, 24);
    write_audio(&audio, 48_000);
    let mut author = app();
    author.open_media_workspace_with(CONFIG).unwrap();
    author.bind_media_clip(INTRO, &video).unwrap();
    author.bind_media_clip(MUSIC, &audio).unwrap();
    assert!(author.media_footage().iter().all(|f| f.problem.is_none()));
    let project = dir.file("edit.bssession");
    author.save_project_as(&project).unwrap();

    let moved = [(&video, dir.file("v.moved")), (&audio, dir.file("a.moved"))];
    for (from, to) in &moved {
        fs::rename(from, to).unwrap();
    }
    let mut app = app();
    app.open_project(&project).expect("open with missing files");
    app.select_studio(StudioId::Media);
    let problems: Vec<_> = app.media_footage().into_iter().map(|f| f.problem).collect();
    assert_eq!(
        problems,
        [&video, &audio].map(|p| Some(FootageError::Missing(p.clone())))
    );
    app.workspace.interactive.media.scrub_to(0.0);
    let error = app.media_workspace_frame().unwrap_err();
    assert_eq!(error, format!("Missing media file: {}", video.display()));
    let Err(error) = app.media_workspace().unwrap().mixer() else {
        panic!("missing sound was mixed as silence");
    };
    assert!(error.contains("Missing media file"), "{error}");
    let out = dir.file("export");
    let error = app.start_media_workspace_export(&out).unwrap_err();
    assert!(error.contains("Missing media file"), "{error}");
    assert!(!out.exists());
    // Drawing the Studio and the other clips still works.
    app.step_and_render().expect("draw the Studio");
    frame_at(&mut app, 5.0);

    for (to, from) in &moved {
        fs::rename(from, to).unwrap();
    }
    assert_colour(&mut app, 0.0, colour(0));
    assert!(app.media_workspace().unwrap().mixer().is_ok());
    assert!(app.media_footage().iter().all(|f| f.problem.is_none()));
}

#[test]
fn bindings_survive_a_project_round_trip() {
    let dir = Dir::new("media-import-round-trip");
    let Some(()) = ffmpeg_or_clear_error(&dir) else {
        return;
    };
    let file = dir.file("Shot — Café 01.mkv");
    write_video(&file, 24, 48);
    let mut author = app();
    author.open_media_workspace_with(CONFIG).unwrap();
    author.bind_media_clip(TERRAIN, &file).unwrap();
    // Cut one second in. The right half goes on where the left half stops.
    let media = &mut author.workspace.interactive.media;
    media.selected_clip_idx = 1;
    media.scrub_to(TERRAIN_START_SEC + 1.0);
    assert!(media.split_selected_at_playhead());
    let bound = author.media_footage();
    let starts: Vec<_> = bound.iter().map(|f| f.footage.source_in_sec).collect();
    assert_eq!(starts, [0.0, 1.0]);
    assert_colour(&mut author, TERRAIN_START_SEC + 1.25, colour(30));

    let project = dir.file("edit.bssession");
    author.save_project_as(&project).unwrap();
    assert!(!author.project_is_dirty());

    let mut reopened = app();
    reopened.open_project(&project).unwrap();
    reopened.select_studio(StudioId::Media);
    assert_eq!(reopened.media_footage(), bound);
    assert!(!reopened.project_is_dirty());
    for sec in [TERRAIN_START_SEC, TERRAIN_START_SEC + 1.25] {
        assert_eq!(frame_at(&mut reopened, sec), frame_at(&mut author, sec));
    }
    // A changed binding is unsaved work, and unbinding is saved too.
    assert!(reopened.unbind_media_clip(TERRAIN).unwrap());
    assert!(reopened.project_is_dirty());
    reopened.save_project().unwrap();
    let mut again = app();
    again.open_project(&project).unwrap();
    assert_eq!(again.media_footage(), bound[1..]);
}

#[test]
fn unsuitable_files_are_refused_and_change_nothing() {
    let dir = Dir::new("media-import-refused");
    let Some(()) = ffmpeg_or_clear_error(&dir) else {
        return;
    };
    let (video, junk) = (dir.file("shot.mkv"), dir.file("notes.mkv"));
    write_video(&video, 24, 4);
    fs::write(&junk, b"not a movie").unwrap();
    let mut app = app();
    for (clip, path, want) in [
        (MUSIC, &video, "no audio track"),
        (INTRO, &junk, "Cannot use media file"),
        (INTRO, &dir.0, "not a regular file"),
        (99, &video, "No media clip"),
    ] {
        let error = app.bind_media_clip(clip, path).unwrap_err();
        assert!(error.contains(want), "{error}");
    }
    assert!(app.media_footage().is_empty());
    assert_eq!(media_ws::capture(&app).unwrap(), None);
}

/// A Media document as saved before footage could be bound: clip 1 trimmed to
/// 3.5 s at -2 dB, with the workspace open.
const OLD_DOCUMENT: &str = "\
BSMEDIA 1
selected_clip_idx=0
playhead_sec=2
timeline_len_sec=16
clip_count=4
clip=1 0 0 3.5 -2 494e54524f5f53484f54
clip=2 0 4.5 6.5 0 5445525241494e5f464c59
clip=3 1 0 11 -4 414d4249454e545f424544
clip=4 1 11 3 -1.5 5346585f5354494e47
timeline_zoom=20
timeline_scroll=0
timeline_bytes=637
timeline\t1
track\t1\tanimation\tHeroAnim
clip\t1\t0\t4064256000000\thero_walk_cycle\t0\tHERO_ANIM
channel\t1\thero.stride
key\t1\t0\t0\t0\tlinear\t-\t-\t-\t-
key\t1\t0\t1016064000000\t1.5707963267948966\tlinear\t-\t-\t-\t-
key\t1\t0\t2032128000000\t3.141592653589793\tlinear\t-\t-\t-\t-
key\t1\t0\t3048192000000\t4.71238898038469\tlinear\t-\t-\t-\t-
key\t1\t0\t4064256000000\t6.283185307179586\tlinear\t-\t-\t-\t-
track\t2\taudio\tScore
clip\t2\t0\t4064256000000\tscore_main\t0\tSCORE_BED
track\t3\tvideo\tCameraReel
clip\t3\t0\t1270080000000\tcamera_intro\t0\tINTRO_CUT
clip\t3\t1270080000000\t1270080000000\tcamera_sculpt\t1270080000000\tSCULPT_FX
clip\t3\t2540160000000\t1524096000000\tcamera_pie\t2540160000000\tFINALE

live_workspace=1
ws_config=128 72 24 48000 1048576
ws_grade=0 0 0 1 1 1 1 1 1 1 0
ws_display=rust_view linear_srgb identity_display_srgb 0 6d656469612d776f726b73706163652d73726762 0
ws_title=0
end
";

#[test]
fn older_projects_without_bindings_open_cleanly() {
    let mut app = app();
    let prepared = media_ws::prepare(OLD_DOCUMENT).expect("open an older document");
    media_ws::install(&mut app, prepared);
    let clip = &app.workspace.interactive.media.clips[0];
    assert_eq!((clip.duration_sec, clip.gain_db), (3.5, -2.0));
    assert!(app.media_footage().is_empty());
    assert!(app.media_workspace().unwrap().mixer().is_ok());

    let mut fresh = self::app();
    fresh.workspace.interactive.media.clips[0].duration_sec = 3.5;
    fresh.open_media_workspace_with(CONFIG).unwrap();
    assert_eq!(frame_at(&mut app, 1.0), frame_at(&mut fresh, 1.0));

    // Without footage the format has not changed, so it saves back the same.
    app.workspace.interactive.media.scrub_to(2.0);
    let saved = media_ws::capture(&app).unwrap().unwrap();
    assert_eq!(saved, OLD_DOCUMENT);
}

#[test]
fn malformed_bindings_are_rejected() {
    let with = |block: &str| {
        let doc = OLD_DOCUMENT.replace("live_workspace=1", &format!("{block}live_workspace=1"));
        media_ws::prepare(&doc).map(|_| ())
    };
    // "/a"
    with("footage_count=1\nfootage=1 0.5 2f61\n").expect("a missing file still opens");
    for block in [
        "footage_count=0\n",
        "footage_count=9\nfootage=1 0 2f61\n",
        "footage_count=2\nfootage=1 0 2f61\n",
        "footage_count=2\nfootage=1 0 2f61\nfootage=1 0 2f61\n",
        "footage_count=1\nfootage=77 0 2f61\n",
        "footage_count=1\nfootage=1 -1 2f61\n",
        "footage_count=1\nfootage=1 NaN 2f61\n",
        "footage_count=1\nfootage=1 0 -\n",
        "footage_count=1\nfootage=1 0 2f0a\n",
        "footage_count=1\nfootage=1 0\n",
    ] {
        assert!(with(block).is_err(), "accepted {block:?}");
    }
}

const CHILD: &str = "W16C_WITHOUT_FFMPEG";

/// Runs [`without_ffmpeg_child`] in a process whose native library folder is empty.
#[test]
fn missing_ffmpeg_gives_a_clear_error() {
    let dir = Dir::new("media-import-no-ffmpeg");
    let native = dir.file("native");
    fs::create_dir(&native).unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &crate::child_test::exact(module_path!(), "without_ffmpeg_child"),
            "--nocapture",
        ])
        .env("FORGE_NATIVE_ROOT", &native)
        .env(CHILD, &dir.0)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && text.contains("checked without FFmpeg"),
        "{text}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn without_ffmpeg_child() {
    // Only does anything in the process started by the test above.
    let Some(dir) = std::env::var_os(CHILD).map(PathBuf::from) else {
        return;
    };
    let path = dir.join("shot.mkv");
    fs::write(&path, b"footage").unwrap();
    let mut app = app();
    let error = app.bind_media_clip(INTRO, &path).unwrap_err();
    assert!(error.starts_with("FFmpeg is unavailable"), "{error}");
    assert!(error.contains("shot.mkv"), "{error}");
    assert!(app.media_footage().is_empty());

    // A project with footage still opens, and says what is wrong.
    app.workspace.interactive.media.trim_selected(-1.0);
    app.open_media_workspace_with(CONFIG).unwrap();
    let doc = media_ws::capture(&app).unwrap().unwrap();
    let hex: String = path
        .to_str()
        .unwrap()
        .bytes()
        .map(|b| format!("{b:02x}"))
        .collect();
    let footage = format!("footage_count=1\nfootage=1 0 {hex}\nlive_workspace=1");
    let doc = doc.replace("live_workspace=1", &footage);
    media_ws::install(&mut app, media_ws::prepare(&doc).unwrap());
    let problem = app.media_footage()[0].problem.clone();
    assert!(
        matches!(problem, Some(FootageError::FfmpegUnavailable { .. })),
        "{problem:?}"
    );
    app.workspace.interactive.media.scrub_to(0.0);
    let error = app.media_workspace_frame().unwrap_err();
    assert!(error.starts_with("FFmpeg is unavailable"), "{error}");
    println!("checked without FFmpeg");
}
