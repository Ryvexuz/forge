//! The MP4 AS prompt exports the pattern reel. A bound timeline and an open
//! song are deliberately different sources, even when all three are present.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp,
    capability_pipeline::execute_real_audio_dsp_wav,
    modes_ui::document_buttons,
    path_requests::AuthoringPathKind,
    resolve_studio_ffmpeg,
    studio_shell::StudioId,
    viewport::{StudioFramebuffer, rgb},
    win32_host::HostEvent,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use timeline::time::Time;

const FIXTURE: &[u8] =
    include_bytes!("../../../../platform/mediaio/tests/fixtures/wav/golden_s16_stereo_48k.wav");
const REEL: &str = "media://deliverables/reel_master.mp4";

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        Self(scratch::create_dir(std::env::temp_dir(), "reel-sources"))
    }

    fn open_song(&self, app: &mut DesktopStudioApp) {
        app.select_studio(StudioId::Audio);
        let daw = app.open_daw_workspace().unwrap();
        daw.import_wav_take("input", Time(0), FIXTURE).unwrap();
        daw.save_daw_file(&self.0.join("studio.daw")).unwrap();
    }

    fn bind(&self, app: &mut DesktopStudioApp) {
        let path = self.0.join("bed.wav");
        fs::write(&path, FIXTURE).unwrap();
        let media = &mut app.workspace.interactive.media;
        let idx = media.clips.iter().position(|c| c.track == 1).unwrap();
        media.selected_clip_idx = idx;
        let id = media.clips[idx].id;
        app.bind_media_clip(id, &path).unwrap();
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Compare visible glyphs in the actual window. Checking a string returned by
// the UI helper would miss a label painted over by the workspace or controls.
#[track_caller]
fn label(fb: &StudioFramebuffer, x: usize, y: usize, text: &str, bg: u32, ink: u32) {
    let mut want = StudioFramebuffer::new(fb.width(), fb.height());
    want.clear(bg);
    want.draw_text(x as i32, y as i32, 1, text, ink);
    let width = want.measure_text_w(text, 1) as usize;
    let mut covered = 0;
    for row in y..y + 13 {
        let start = row * fb.width() + x;
        for i in start..start + width {
            if want.pixels()[i] != bg {
                covered += 1;
            }
            assert_eq!(fb.pixels()[i], want.pixels()[i], "{text:?} at pixel {i}");
        }
    }
    assert!(covered > 0, "no ink for {text:?}");
}

#[track_caller]
fn legend(app: &mut DesktopStudioApp, headings: [&str; 2], details: [&str; 2]) {
    app.step_and_render().unwrap();
    let fb = app.framebuffer();
    let p = fb.palette();
    let accent = p.resolve_accent(app.active_studio);
    for (i, x) in [26, 440].into_iter().enumerate() {
        label(fb, x, 678, headings[i], p.bar_bg, accent);
        label(fb, x, 693, details[i], p.bar_bg, p.legend_text);
    }
}

#[test]
fn live_sources_show_the_song_and_input_even_after_switching_to_media() {
    let project = Project::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    legend(
        &mut app,
        [
            "Audio pattern   |   WAV to DB + MP4 reel",
            "DAW v2   |   Song master and stems",
        ],
        [
            "Recording inactive   |   No song open",
            "REOPEN MIX   |   Offline mix",
        ],
    );

    project.open_song(&mut app);
    app.step_and_render().unwrap();
    let panel = rgb(27, 36, 52);
    label(
        app.framebuffer(),
        32,
        194,
        "Song   studio.daw",
        panel,
        rgb(235, 240, 247),
    );
    label(
        app.framebuffer(),
        32,
        566,
        "Record: idle",
        panel,
        rgb(161, 182, 205),
    );

    app.select_studio(StudioId::Media);
    let reel = "MP4/MP4 AS | Viewport reel + pattern | 2 s, 30 frames at 15 fps";
    let generated = "Palette   media_deliver   |   Generated timeline movie at 24 fps";
    let bound = "Palette   media_deliver   |   Bound timeline movie at 24 fps";
    legend(
        &mut app,
        [reel, generated],
        [
            "Recording idle   |   Song   studio.daw",
            "0/4 bound   |   Selected   generated",
        ],
    );

    project.bind(&mut app);
    app.daw_workspace_mut()
        .unwrap()
        .set_strip_mute("input", true)
        .unwrap();
    let song = "Recording idle   |   Edited song   studio.daw";
    legend(
        &mut app,
        [reel, bound],
        [song, "1/4 bound   |   Selected   bound   bed.wav"],
    );

    // A missing clip remains bound. Selecting a generated clip must change
    // only the selection, even while that first binding is offline.
    fs::remove_file(project.0.join("bed.wav")).unwrap();
    app.workspace.interactive.media.select_next_clip();
    legend(
        &mut app,
        [reel, bound],
        [song, "1/4 bound   |   Selected   generated"],
    );
}

fn export_as(app: &mut DesktopStudioApp, path: &Path) {
    let action = document_buttons(StudioId::Media)
        .iter()
        .find(|b| b.label == "MP4 AS")
        .unwrap()
        .action;
    app.execute_mode_ui_action(action).unwrap();
    assert!(
        app.path_requests
            .path_kind()
            .is_some_and(|kind| kind == AuthoringPathKind::ExportMediaMp4)
    );
    for _ in 0..app.path_requests.text().unwrap().chars().count() {
        app.handle_event(HostEvent::TextBackspace).unwrap();
    }
    for ch in path.to_str().unwrap().chars() {
        app.handle_event(HostEvent::TextChar(ch)).unwrap();
    }
    app.handle_event(HostEvent::TextEnter).unwrap();
    assert!(
        app.project_prompt().is_none(),
        "{:?}",
        app.path_requests.error()
    );
    let reel = app.workspace.context.doc.db.get_by_uri(REEL).unwrap();
    assert_eq!(reel.payload.as_slice(), fs::read(path).unwrap());
}

fn output(command: &mut Command) -> Vec<u8> {
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn decode(path: &Path, args: &[&str]) -> Vec<u8> {
    output(
        Command::new(resolve_studio_ffmpeg().unwrap())
            .args(["-v", "error", "-xerror", "-i"])
            .arg(path)
            .args(args)
            .arg("pipe:1"),
    )
}

fn check_video(path: &Path) {
    let probe = resolve_studio_ffmpeg()
        .unwrap()
        .with_file_name(if cfg!(windows) {
            "ffprobe.exe"
        } else {
            "ffprobe"
        });
    let fps = output(
        Command::new(probe)
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=avg_frame_rate",
                "-of",
                "csv=p=0",
            ])
            .arg(path),
    );
    assert_eq!(String::from_utf8(fps).unwrap().trim(), "15/1");
    // The reel shows the base viewport with the current timeline playhead,
    // starting at a non-zero scrub position. Decode every presentation frame.
    let frames = decode(
        path,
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
    assert_eq!(frames.len(), 30 * 246 * 72);
    for (index, frame) in frames.as_chunks::<{ 246 * 72 }>().0.iter().enumerate() {
        let column = (0..246)
            .max_by_key(|&x| {
                frame
                    .as_chunks::<246>()
                    .0
                    .iter()
                    .map(|row| u32::from(row[x]))
                    .sum::<u32>()
            })
            .unwrap();
        let expected = ((0.75 + index as f64 / 15.) * 246. / 16.).round() as usize;
        assert!(
            column.abs_diff(expected) <= 2,
            "frame {index}: playhead {column}, expected {expected}"
        );
    }
}

fn samples(bytes: &[u8]) -> Vec<[i16; 2]> {
    assert_eq!(bytes.len(), 44_100 * 4, "two seconds at stereo 22.05 kHz");
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|s| {
            [
                i16::from_le_bytes([s[0], s[1]]),
                i16::from_le_bytes([s[2], s[3]]),
            ]
        })
        .collect()
}

// Compare each channel with the uncompressed WAV from the existing pattern
// renderer. A swapped pair or a silent channel must fail independently.
fn decoded_pattern(app: &mut DesktopStudioApp, path: &Path) -> Vec<[i16; 2]> {
    let wav = execute_real_audio_dsp_wav(
        &mut app.workspace.interactive.audio.clone(),
        &mut asset_db::AssetDb::new(),
    )
    .unwrap();
    let source = mediaio::wav::decode_wav(
        &wav.wav_bytes,
        &mediaio::limits::DecodeLimits::standard_4k(),
    )
    .unwrap();
    let reference = samples(&source.data);
    export_as(app, path);
    check_video(path);
    let audio = samples(&decode(path, &["-map", "0:a:0", "-f", "s16le"]));
    for channel in 0..2 {
        let mut energy = 0.;
        let mut error = [0., 0.];
        for (actual, expected) in audio.iter().zip(&reference) {
            energy += f64::from(expected[channel]).powi(2);
            for i in 0..2 {
                error[i] += (f64::from(actual[channel]) - f64::from(expected[i])).powi(2);
            }
        }
        assert!(
            energy > 0. && error[channel] < 0.1 * energy,
            "channel {channel} error {error:?} vs {energy}"
        );
        assert!(
            error[channel] < error[1 - channel],
            "channel {channel} swapped {error:?}"
        );
    }
    audio
}

#[test]
fn mp4_as_uses_the_pattern_from_zero_even_with_a_bound_edit_and_song() {
    let project = Project::new();
    let mut app = DesktopStudioApp::new_cpu_preview();
    project.open_song(&mut app);
    app.select_studio(StudioId::Media);
    app.paused = true;
    project.bind(&mut app);
    app.workspace.interactive.media.scrub_to(0.75);
    app.sync_timeline_playhead_from_media();
    let before = decoded_pattern(&mut app, &project.0.join("initial.mp4"));
    let song = app.daw_workspace().unwrap().save_daw_bytes().unwrap();

    // Mute one existing pattern track without changing the notes or song.
    app.workspace.interactive.audio.toggle_track_mute(3);
    let edited = decoded_pattern(&mut app, &project.0.join("pattern.mp4"));
    assert_eq!(app.daw_workspace().unwrap().save_daw_bytes().unwrap(), song);
    for channel in 0..2 {
        assert!(
            before
                .iter()
                .zip(&edited)
                .any(|(a, b)| a[channel].abs_diff(b[channel]) > 1000)
        );
    }

    let daw = app.daw_workspace_mut().unwrap();
    daw.set_strip_mute("input", true).unwrap();
    assert_ne!(daw.save_daw_bytes().unwrap(), song);
    let after_song = decoded_pattern(&mut app, &project.0.join("song.mp4"));
    assert!(
        edited == after_song,
        "song edits changed the pattern reel audio"
    );
}
