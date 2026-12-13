use desktop_studio::{DesktopStudioApp, resolve_studio_ffmpeg, studio_shell::StudioId};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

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

fn check_reel(bpm: usize) {
    let mut app = DesktopStudioApp::new();
    app.select_studio(StudioId::Media);
    app.paused = true;
    app.workspace.interactive.media.scrub_to(1.0);
    app.sync_timeline_playhead_from_media();
    let start = app.timeline_view.playhead;
    let audio = &mut app.workspace.interactive.audio;
    audio.bpm = bpm as f32;
    audio.steps = [[false; 16]; 4];
    // One kick half a second into the pattern, at every tempo under test.
    audio.steps[0][bpm / 30] = true;
    audio.playing = true;
    let path = output(&bpm.to_string());
    let len = app.export_media_mp4(&path, 30).unwrap();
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
    for i in [0, 15, 29] {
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
        let expected = (246.0 * (1.0 + i as f32 / 15.0) / 16.0).round() as usize;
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
    assert!(
        (44100..45124).contains(&samples.len()),
        "decoded samples including AAC padding: {}",
        samples.len()
    );
    let onset = samples
        .iter()
        .position(|&v| v > 1000)
        .expect("missing kick");
    println!(
        "kick at sample {onset}, decoded {} samples with AAC padding",
        samples.len()
    );
    assert!(onset.abs_diff(11025) < 220, "kick starts at sample {onset}");
    assert!(
        samples[33075..].iter().all(|&v| v < 100),
        "expected quiet tail"
    );
    let record = app.workspace.context.doc.db.get_by_uri(REEL).unwrap();
    assert_eq!(record.metadata["frames"], "30");
    assert_eq!(record.metadata["fps"], "15");
    assert_eq!(record.payload.as_slice(), std::fs::read(&path).unwrap());
    assert_eq!(app.workspace.interactive.media.last_mp4_bytes, len);
    assert_eq!(app.timeline_view.playhead, start);
    assert_eq!(app.workspace.interactive.media.playhead_sec, 1.0);
    assert_eq!(app.workspace.interactive.audio.playhead_step, 0);
    assert!(app.workspace.interactive.audio.playing);
    assert!(app.paused);
    assert!(!app.workspace.interactive.media.playing);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn short_pattern_is_padded() {
    check_reel(240);
}
#[test]
fn default_tempo_keeps_last_frame() {
    check_reel(120);
}
#[test]
fn long_pattern_is_trimmed() {
    check_reel(60);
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
