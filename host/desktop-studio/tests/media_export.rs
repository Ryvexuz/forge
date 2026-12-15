use desktop_studio::{DesktopStudioApp, resolve_studio_ffmpeg, studio_shell::StudioId};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

use timeline::time::Rate;

const REEL: &str = "media://deliverables/reel_master.mp4";

fn output(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("studio-media-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("reel.mp4")
}

fn decode(path: &Path, options: &[&str]) -> Vec<u8> {
    let out = Command::new(resolve_studio_ffmpeg().unwrap())
        .args(["-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(options)
        .arg("pipe:1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

// At 15.5 s, both 24 and 30000/1001 fps show source frame 465 followed by
// 466. Only five foreground pixels in the last glyph distinguish these labels.
// Test the actual movie: a correct raw frame can lose this edit in H.264.
fn check_source_frame_transition(path: &Path) {
    let gray = decode(
        path,
        &[
            "-map",
            "0:v:0",
            "-vf",
            "crop=212:16:32:296,format=gray",
            "-frames:v",
            "2",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
        ],
    );
    const SIZE: usize = 212 * 16;
    assert_eq!(gray.len(), 2 * SIZE);
    let mut fb = desktop_studio::viewport::StudioFramebuffer::new(1280, 720);
    let mut label = |frame| {
        fb.clear(0xff000000);
        // The fixed-width numeric fields determine the last glyph's position.
        fb.draw_text(
            0,
            2,
            1,
            &format!("ANM:0.00 AUD:+0.00 VID:F{frame}"),
            0xffffffff,
        );
        fb.pixels()
            .as_chunks::<1280>()
            .0
            .iter()
            .take(16)
            .flat_map(|row| &row[..212])
            .map(|px| *px as u8 > 127)
            .collect::<Vec<_>>()
    };
    let before = label(465);
    let after = label(466);
    let mut changes = 0;
    for i in 0..SIZE {
        if before[i] != after[i] {
            changes += 1;
            let levels = (gray[i], gray[SIZE + i]);
            assert_eq!(
                (levels.0 > 127, levels.1 > 127),
                (before[i], after[i]),
                "F465 to F466 at pixel {i}: {levels:?}"
            );
        }
    }
    assert!(changes > 0, "source labels were indistinguishable");
}

fn check_reel(
    bpm: usize,
    start_seconds: f32,
    num: i64,
    den: i64,
    expected_samples: usize,
    fps: &str,
) {
    let mut app = DesktopStudioApp::new();
    app.select_studio(StudioId::Media);
    app.paused = true;
    app.workspace.interactive.media.scrub_to(start_seconds);
    app.sync_timeline_playhead_from_media();
    let start = app.timeline_view.playhead;
    let audio = &mut app.workspace.interactive.audio;
    audio.bpm = bpm as f32;
    audio.steps = [[false; 16]; 4];
    // One kick half a second into the pattern, at every tempo under test.
    audio.steps[0][bpm / 30] = true;
    audio.playing = true;
    let path = output(&format!("{bpm}-{num}-{den}"));
    let previous = app.framebuffer().pixels().to_owned();
    let live = app.timeline_sample;
    let len = if num == 15 && den == 1 {
        app.export_media_mp4(&path, 30).unwrap()
    } else {
        app.export_media_mp4_at_rate(&path, 30, Rate::new(num, den).unwrap())
            .unwrap()
    };
    assert!(previous == app.framebuffer().pixels());
    assert_eq!(live, app.timeline_sample);
    if start_seconds == 15.5 {
        check_source_frame_transition(&path);
    }
    // Decode a narrow strip spanning the visible playhead. No frame-rate conversion.
    let video = decode(
        &path,
        &[
            "-map",
            "0:v:0",
            "-vf",
            "crop=246:72:60:200,format=gray",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
        ],
    );
    const SIZE: usize = 246 * 72;
    println!("{bpm} BPM, {} decoded frames", video.len() / SIZE);
    assert_eq!(video.len(), 30 * SIZE);
    for i in 0..30 {
        let frame = &video[i * SIZE..(i + 1) * SIZE];
        let x = (0..246)
            .max_by_key(|&x| {
                frame
                    .as_chunks::<246>()
                    .0
                    .iter()
                    .map(|row| u32::from(row[x]))
                    .sum::<u32>()
            })
            .unwrap();
        let t = (f64::from(start_seconds) + (i as i64 * den) as f64 / num as f64) % 16.0;
        let expected = ((246.0 * t / 16.0).round() as usize).min(244);
        println!("frame {i}: playhead column {x}, expected {expected}");
        assert!(
            x.abs_diff(expected) <= 2,
            "frame {i}: playhead at {x}, expected {expected}"
        );
    }
    let pcm = decode(
        &path,
        &["-map", "0:a:0", "-ac", "1", "-ar", "22050", "-f", "s16le"],
    );
    let samples: Vec<_> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&v| i16::from_le_bytes(v).unsigned_abs())
        .collect();
    assert_eq!(samples.len(), expected_samples);
    let onset = samples
        .iter()
        .position(|&v| v > 1000)
        .expect("missing kick");
    println!(
        "kick at sample {onset}, decoded {} presented samples",
        samples.len()
    );
    assert!(onset.abs_diff(11025) < 24, "kick starts at sample {onset}");
    assert!(
        samples[19845..].iter().all(|&v| v < 100),
        "expected quiet tail"
    );
    let record = app.workspace.context.doc.db.get_by_uri(REEL).unwrap();
    assert_eq!(record.metadata["frames"], "30");
    assert_eq!(record.metadata["fps"], fps);
    assert_eq!(
        record.metadata["audio_samples"],
        expected_samples.to_string()
    );
    assert_eq!(record.payload.as_slice(), std::fs::read(&path).unwrap());
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, len);
    assert_eq!(app.timeline_view.playhead, start);
    assert_eq!(app.workspace.interactive.media.playhead_sec, start_seconds);
    assert_eq!(app.workspace.interactive.audio.playhead_step, 0);
    assert!(app.workspace.interactive.audio.playing);
    assert!(app.paused);
    assert!(!app.workspace.interactive.media.playing);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn short_pattern_is_padded() {
    check_reel(240, 1., 15, 1, 44_100, "15");
}
#[test]
fn default_tempo_keeps_last_frame() {
    check_reel(120, 1., 15, 1, 44_100, "15");
}
#[test]
fn long_pattern_is_trimmed() {
    check_reel(60, 1., 15, 1, 44_100, "15");
}

#[test]
fn film_and_ntsc_wrap_with_exact_audio_lengths() {
    check_reel(120, 15.5, 24, 1, 27_563, "24");
    check_reel(240, 15.5, 30_000, 1001, 22_072, "30000/1001");
}

#[test]
fn rejected_publication_keeps_last_reel_and_live_frame() {
    let mut app = DesktopStudioApp::new();
    app.select_studio(StudioId::Media);
    app.workspace.interactive.media.scrub_to(15.99);
    app.sync_timeline_playhead_from_media();
    let path = output("late");
    let prior = app.export_media_mp4(&path, 1).unwrap();
    let reel = std::fs::read(&path).unwrap();
    let blocked = path.with_extension("dir");
    std::fs::create_dir(&blocked).unwrap();
    let live = app.framebuffer().pixels().to_owned();
    let start = app.timeline_view.playhead;
    let err = app.export_media_mp4(&blocked, 2).unwrap_err();
    assert!(err.contains("publish MP4"), "{err}");
    assert!(blocked.is_dir());
    assert_eq!(std::fs::read(&path).unwrap(), reel);
    assert_eq!(
        app.workspace
            .context
            .doc
            .db
            .get_by_uri(REEL)
            .unwrap()
            .payload
            .as_slice(),
        reel
    );
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, prior);
    assert_eq!(app.timeline_view.playhead, start);
    assert!(app.framebuffer().pixels() == live);
    assert_eq!(
        std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
        2
    );
    std::fs::remove_dir(blocked).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn render_error_preserves_transport_and_last_deliverable() {
    let mut app = DesktopStudioApp::new();
    let path = output("error");
    std::fs::write(&path, b"previous export").unwrap();
    app.paused = true;
    app.workspace.interactive.media.playing = false;
    app.workspace.context.core_copies = 1;
    let err = app.export_media_mp4(&path, 1).unwrap_err();
    assert!(err.contains("core_copies"), "{err}");
    assert!(app.paused);
    assert!(!app.workspace.interactive.media.playing);
    assert_eq!(std::fs::read(&path).unwrap(), b"previous export");
    assert!(app.workspace.context.doc.db.get_by_uri(REEL).is_none());
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, 0);
    std::fs::remove_file(path).unwrap();
}
