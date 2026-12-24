//! Continue W21-B across the installed stdio transport and the public window
//! events. The title and grade are authored with the workspace API. A cold
//! process must preserve them, while today's bound movie verb uses the cut
//! and its bound sound without the open workspace's presentation settings.
#[path = "agent_protocol/client.rs"]
pub mod client;
mod media_fixture;
mod scratch;

use agent_api::{mcp::json_obj, parse_json};
use client::{AgentSessionClient as Studio, Scratch, s};
use compositor::{ColorWheelsGrade, decode_png};
use daw::project::Project;
use desktop_studio::{
    DesktopStudioApp as App,
    agent_studio_tools::{TOOL_OPEN_PROJECT, TOOL_SAVE_PROJECT},
    daw_workspace::DawWorkspace,
    media_delivery::{
        deliver::{DeliveryManifest, resolve_ffprobe_for_ffmpeg},
        manifest_path_for,
    },
    media_workspace::{MediaFrame, MediaWorkspaceConfig},
    orchard::project::Cut,
    resolve_studio_ffmpeg,
    studio_shell::StudioId,
    win32_host::HostEvent,
};
use foundation::sha256::sha256_hex;
use media_fixture::Files;
use motion_graphics::{LayerContent, MotionComp, MotionLayer, ShapedTextStyle, Transform2D};
use std::{collections::BTreeMap, fs, path::Path, process::Command};
use text::font::FontFace;
use timeline::time::{TICKS_PER_SECOND, Time};

type Stereo = [i16; 2];
const SONG: &[u8] = include_bytes!("../../../domains/audio/daw/tests/fixtures/v2_project.daw");
const RATE: usize = 48_000;
const FIRST: usize = RATE / 2;
const RANGE: [&str; 2] = ["12", "15"]; // The edit to the second shot is at frame 13.

fn studio(dir: &Scratch) -> Studio {
    let mut child = Studio::spawn(
        dir,
        &[
            "--agent",
            "--mcp",
            "--grant",
            "scene_mutate",
            "--out",
            dir.out.to_str().unwrap(),
        ],
    );
    child.initialize();
    child
}

#[track_caller]
fn field<'a>(text: &'a str, key: &str) -> &'a str {
    text.split(';')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(k, v)| (k == key).then_some(v))
        .unwrap_or_else(|| panic!("{key} missing from {text}"))
}

#[track_caller]
fn song_state(child: &mut Studio, tracks: usize, midi: usize) {
    let state = child.query(&["daw"]);
    for expected in [
        format!("tracks={tracks}"),
        format!("midi={midi}"),
        "inserts=0".into(),
        "playback=idle".into(),
        "record=idle".into(),
    ] {
        assert!(state.split_whitespace().any(|s| s == expected), "{state}");
    }
}

fn audio_doc(child: &mut Studio) -> String {
    let docs = child.query(&["project_docs"]);
    let digest = field(&docs, "audio_daw");
    assert_eq!(digest.len(), 64, "{docs}");
    digest.to_owned()
}

#[track_caller]
fn wav(path: &Path) -> Vec<Stereo> {
    let (rate, samples) = daw::decode_pcm16_wav(&fs::read(path).unwrap()).unwrap();
    assert_eq!(rate as usize, RATE);
    samples
}

#[track_caller]
fn scaled(actual: &[Stereo], source: &[Stereo], gain: f64, tolerance: f64) {
    assert_eq!(actual.len(), source.len());
    for (frame, (got, want)) in actual.iter().zip(source).enumerate() {
        for ch in 0..2 {
            let error = f64::from(got[ch]) - gain * f64::from(want[ch]);
            assert!(
                error.abs() <= tolerance,
                "frame {frame}, ch {ch}: {got:?} vs {gain} × {want:?}"
            );
        }
    }
}

// The gain and mute controls have no fields in query daw. Inspect the current
// document after each edit, then read the pre- and post-undo files themselves.
fn score(dir: &Scratch, source: &[Stereo]) -> (String, Vec<Stereo>) {
    let mut child = studio(dir);
    child.run_verb_ok("daw_open", &[]);
    child.run_verb_ok("daw_import", &["lead.wav"]);
    song_state(&mut child, 1, 0);
    let original = audio_doc(&mut child);
    child.run_verb_ok("daw_track_gain", &["lead", "0.75"]);
    let gained = audio_doc(&mut child);
    assert_ne!(gained, original);
    child.run_verb_ok("daw_track_mute", &["lead", "on"]);
    let muted = audio_doc(&mut child);
    assert_ne!(muted, gained);
    child.run_verb_ok("daw_undo", &[]);
    assert_eq!(audio_doc(&mut child), gained);
    child.run_verb_ok("daw_redo", &[]);
    assert_eq!(audio_doc(&mut child), muted);
    child.run_verb_ok("daw_export", &["muted"]);
    let silent = wav(&dir.out.join("muted/master.wav"));
    assert!(silent.len() >= FIRST + source.len() && silent.iter().all(|p| *p == [0; 2]));

    child.run_verb_ok("daw_track_mute", &["lead", "off"]);
    assert_eq!(audio_doc(&mut child), gained);
    child.run_verb_ok("daw_export", &["mix"]);
    child.run_verb_ok("daw_save", &["score.daw"]);
    song_state(&mut child, 1, 0);
    child.close();
    let master = wav(&dir.out.join("mix/master.wav"));
    let stem = wav(&dir.out.join("mix/stem-lead.wav"));
    assert_eq!(master.len(), silent.len());
    scaled(&master, &stem, 1., 0.);
    assert!(master[..FIRST].iter().all(|p| *p == [0; 2]));
    scaled(&master[FIRST..FIRST + source.len()], source, 0.75, 1.);
    assert!(master[FIRST + source.len()..].iter().all(|p| *p == [0; 2]));
    (gained, master)
}

fn press(app: &mut App, x: i32, y: i32) {
    for event in [
        HostEvent::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
        HostEvent::ViewportPointerUp,
    ] {
        assert!(app.handle_event(event).unwrap());
    }
}

fn saved_edit(dir: &Scratch) -> [MediaFrame; 2] {
    let mut app = media_fixture::app();
    app.select_studio(StudioId::Audio);
    let daw = app.open_daw_workspace().unwrap();
    daw.load_daw_file(&dir.out.join("score.daw")).unwrap();
    assert_eq!(daw.strip_gain("lead").unwrap(), Some(0.75));
    assert!(!daw.strip_mute("lead").unwrap());
    // Exercise the actual +3 dB and MUTE buttons. Return to the exact
    // gain saved by the child so the original bounce stays in sync.
    press(&mut app, 276, 539);
    press(&mut app, 99, 539);
    let daw = app.daw_workspace().unwrap();
    let gain = daw.strip_gain("lead").unwrap().unwrap();
    assert!((20. * (gain / 0.75).log10() - 3.).abs() < 1e-5);
    assert!(daw.strip_mute("lead").unwrap());
    assert!(app.handle_event(HostEvent::Undo).unwrap());
    assert!(!app.daw_workspace().unwrap().strip_mute("lead").unwrap());
    assert!(app.handle_event(HostEvent::Undo).unwrap());
    assert_eq!(
        app.daw_workspace().unwrap().strip_gain("lead").unwrap(),
        Some(0.75)
    );
    app.select_studio(StudioId::Media);
    app.open_media_workspace_with(MediaWorkspaceConfig {
        width: 128,
        height: 72,
        ..MediaWorkspaceConfig::LIVE
    })
    .unwrap();
    app.bind_media_clip(1, &dir.out.join("a.mkv")).unwrap();
    app.bind_media_clip(3, &dir.out.join("mix/master.wav"))
        .unwrap();
    media_fixture::split(&mut app, 13. / 24.);
    let second = app
        .workspace
        .interactive
        .media
        .clips
        .iter()
        .find(|c| c.track == 0 && c.id != 1)
        .unwrap()
        .id;
    app.bind_media_clip(second, &dir.out.join("b.mkv")).unwrap();
    media_fixture::frame(&mut app, 60, 12, 24);
    let ws = app.media_workspace_mut().unwrap();
    let next = ws.render_frame(13).unwrap();
    assert!(next.rgba[0][0].abs_diff(176) <= 3);
    assert!(next.rgba[0][1].abs_diff(30) <= 3);
    ws.set_grade(ColorWheelsGrade {
        exposure_stops: -2.,
        ..Default::default()
    })
    .unwrap();
    // The contact sheet uses each shot's midpoint. Establish that the
    // graded pictures alone have no white pixels at those exact times.
    let midpoints = [6, 30];
    let white_pixels = |shot: &MediaFrame| {
        shot.rgba
            .iter()
            .filter(|p| p[..3].iter().all(|v| *v > 240))
            .count()
    };
    for index in midpoints {
        assert_eq!(white_pixels(&ws.render_frame(index).unwrap()), 0);
    }
    let mut title = MotionComp::new(128, 72, 4096, 8, 256, 2.).unwrap();
    title.add_font(
        FontFace::from_file(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../platform/text/tests/fonts/latin_regular.ttf"),
        )
        .unwrap(),
    );
    // Frame 6 is only 250 ms in. Give each glyph a three-frame fade with
    // half-frame staggering so even the last letter is opaque by frame 5.
    let mut style = ShapedTextStyle::new("TAKE", 24., [255; 4]);
    style.animator.anim_duration = 3. / 24.;
    style.animator.stagger_per_glyph = 0.5 / 24.;
    title
        .add_layer(MotionLayer {
            id: 0,
            parent: None,
            transform: Transform2D {
                tx: 8.,
                ty: 22.,
                ..Default::default()
            },
            tx_expr: None,
            ty_expr: None,
            content: LayerContent::ShapedText { style, opacity: 1. },
        })
        .unwrap();
    ws.set_title(title, 0.).unwrap();
    assert_eq!(white_pixels(&ws.render_frame(0).unwrap()), 0);
    let shots = midpoints.map(|i| ws.render_frame(i).unwrap());
    for shot in &shots {
        let count = white_pixels(shot);
        assert!(
            count > 50,
            "frame {} has only {count} white title pixels",
            shot.index
        );
    }
    assert!(
        shots[1].rgba[0][0] < 120,
        "exposure change did not reach the picture"
    );
    app.save_project_as(&dir.out.join("cut.bssession")).unwrap();
    shots
}

fn live_retry(child: &mut Studio, dir: &Scratch, shots: &[MediaFrame; 2], master: &[Stereo]) {
    let live = dir.out.join("cut_artifacts/live/media/reel");
    fs::create_dir_all(&live).unwrap();
    // Force refusal at the last member of the delivery set. The first
    // three members, the project and the incumbent must not be touched.
    let previous = live.join("reel_delivery.json");
    fs::write(&previous, b"independent work").unwrap();
    let before = dir.entries();
    let project = dir.out.join("cut.bssession");
    let bytes = fs::read(&project).unwrap();
    let error = child.run_verb_failed("media_live_delivery", &["reel"]);
    assert!(
        error.contains("unowned") && error.contains("reel_delivery.json"),
        "{error}"
    );
    assert_eq!(dir.entries(), before);
    assert!(fs::read(project).unwrap() == bytes);
    assert_eq!(fs::read(&previous).unwrap(), b"independent work");
    fs::rename(previous, dir.out.join("preserved.json")).unwrap();
    let delivered = child.run_verb_reply("media_live_delivery", &["reel"]);
    assert!(delivered.contains("manifest="), "{delivered}");
    let (width, _, poster) = decode_png(&fs::read(live.join("reel_poster.png")).unwrap()).unwrap();
    // The 128x72 sources fit unscaled on the contact sheet. Compare each
    // pixel, including the saved font, across the edit.
    assert_eq!(width, 2 * 128 + 3 * 4);
    for (i, shot) in shots.iter().enumerate() {
        assert_eq!((shot.width, shot.height), (128, 72));
        assert_eq!(shot.rgba.len(), 128 * 72);
        for (y, row) in shot.rgba.as_chunks::<128>().0.iter().enumerate() {
            let start = (y + 4) * width + 4 + i * 132;
            assert!(
                row.as_slice() == &poster[start..start + 128],
                "poster shot {i} row {y}"
            );
        }
    }
    let mix = wav(&live.join("reel_mix.wav"));
    assert_eq!(mix.len(), RATE * 2);
    // Apply the declared normalization gain to the independent stereo
    // reference. The manifest rounds dB values to three decimal places.
    let manifest =
        parse_json(&fs::read_to_string(live.join("reel_delivery.json")).unwrap()).unwrap();
    let audio = manifest.get("audio").unwrap();
    assert_eq!(audio.get("target_lufs").unwrap().as_f64(), Some(-23.));
    let gain_db = audio.get("applied_gain_db").unwrap().as_f64().unwrap();
    scaled(&mix, &master[..mix.len()], 10_f64.powf(gain_db / 20.), 8.);
}

#[track_caller]
fn output(cmd: &mut Command) -> Vec<u8> {
    let result = cmd.output().unwrap();
    assert!(
        result.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

// Use the staged tools as independent readers. Never ask the decoder to
// resample, change channel count, change frame rate or fit the expected length.
fn probe(movie: &Path, stream: &str, fields: &str) -> BTreeMap<String, String> {
    let tool = resolve_ffprobe_for_ffmpeg(&resolve_studio_ffmpeg().unwrap()).unwrap();
    let bytes = output(
        Command::new(tool)
            .args([
                "-v",
                "error",
                "-select_streams",
                stream,
                "-show_entries",
                fields,
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(movie),
    );
    String::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|line| {
            let (k, v) = line.split_once('=').unwrap();
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

fn decode(movie: &Path, args: &[&str]) -> Vec<u8> {
    output(
        Command::new(resolve_studio_ffmpeg().unwrap())
            .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
            .arg(movie)
            .args(["-threads", "1"])
            .args(args)
            .arg("pipe:1"),
    )
}

fn check_movie(movie: &Path, reply: &str, codec: &str, source: &[Stereo]) {
    let manifest =
        DeliveryManifest::from_json_str(&fs::read_to_string(manifest_path_for(movie)).unwrap())
            .unwrap();
    assert_eq!(field(reply, "frames"), "3");
    assert_eq!(field(reply, "samples"), "6000");
    assert_eq!(field(reply, "av_equal"), "true");
    assert_eq!(field(reply, "sha256"), manifest.sha256_hex);
    assert_eq!(sha256_hex(&fs::read(movie).unwrap()), manifest.sha256_hex);
    assert_eq!(manifest.audio_sample_count, 6000);
    assert_eq!(manifest.frame_count, 3);
    assert!(manifest.sidecar_wav_path.is_none());

    let video = probe(
        movie,
        "v:0",
        "stream=codec_name,width,height,avg_frame_rate,duration,color_space,color_range",
    );
    let audio = probe(
        movie,
        "a:0",
        "stream=codec_name,sample_rate,channels,duration",
    );
    assert_eq!(video["codec_name"], "h264");
    assert_eq!(video["width"], "3840");
    assert_eq!(video["height"], "2160");
    assert_eq!(video["color_space"], "bt709");
    assert_eq!(video["color_range"], "tv");
    assert_eq!(video["avg_frame_rate"], "24/1");
    assert_eq!(audio["codec_name"], codec);
    assert_eq!(audio["sample_rate"], "48000");
    assert_eq!(audio["channels"], "2");
    for stream in [video, audio] {
        let seconds = stream["duration"].parse::<f64>().unwrap();
        assert!((seconds - 0.125).abs() < 1. / RATE as f64, "{stream:?}");
    }

    let rgb = decode(
        movie,
        &[
            "-map",
            "0:v:0",
            "-vf",
            // A 120:1 reduction with swscale's default fixed-point filter
            // can shift even a constant, uncompressed color by nine levels.
            // Retain the stream's own matrix and range during downsampling.
            "scale=32:18:flags=accurate_rnd+full_chroma_int",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
        ],
    );
    const BYTES: usize = 32 * 18 * 3;
    assert_eq!(rgb.len(), 3 * BYTES);
    // Marker 12 in the first file, then markers 0 and 1 in the new one.
    // Every pixel should match the plain bound file, including the title area.
    for (frame, want) in
        rgb.as_chunks::<BYTES>()
            .0
            .iter()
            .zip([[60, 78, 172], [176, 30, 220], [176, 34, 216]])
    {
        for pixel in frame.as_chunks::<3>().0 {
            assert!(
                pixel.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 8),
                "{movie:?} {pixel:?} vs {want:?}"
            );
        }
    }
    assert!(rgb[BYTES + 1] < rgb[2 * BYTES + 1] && rgb[BYTES + 2] > rgb[2 * BYTES + 2]);

    let bytes = decode(movie, &["-map", "0:a:0", "-f", "s16le"]);
    let (frames, tail) = bytes.as_chunks::<4>();
    assert!(tail.is_empty());
    let pcm: Vec<Stereo> = frames
        .iter()
        .map(|p| {
            [
                i16::from_le_bytes([p[0], p[1]]),
                i16::from_le_bytes([p[2], p[3]]),
            ]
        })
        .collect();
    assert_eq!(source.len(), 6000);
    if codec == "pcm_s16le" {
        scaled(&pcm, source, 1., 2.);
    } else {
        // AAC may pad the last 1024-sample packet. Compare the full program,
        // including the first sample and the quiet tail, per channel.
        assert!(
            (6000..=6144).contains(&pcm.len()),
            "AAC frames {}",
            pcm.len()
        );
        for ch in 0..2 {
            let mut error = 0.;
            let mut energy = 0.;
            for (got, want) in pcm.iter().zip(source) {
                energy += f64::from(want[ch]).powi(2);
                error += (f64::from(got[ch]) - f64::from(want[ch])).powi(2);
            }
            assert!(
                energy > 0. && error / energy < 0.04,
                "AAC ch {ch} relative squared error {}",
                error / energy
            );
        }
        assert!(pcm[5600..].iter().flatten().all(|s| s.unsigned_abs() < 20));
    }
}

#[test]
fn cold_stdio_relinks_and_preserves_the_look_while_bound_movies_use_the_plain_cut() {
    let dir = Scratch::new("av-installed");
    fs::create_dir(&dir.out).unwrap();
    let files = Files::new();
    let (lead, source) = files.wave();
    assert!(source.iter().filter(|p| p[0] != p[1]).count() > 4000);
    fs::copy(lead, dir.out.join("lead.wav")).unwrap();
    fs::copy(files.picture(60, 24), dir.out.join("a.mkv")).unwrap();
    let second = dir.out.join("b.mkv");
    fs::copy(files.picture(176, 24), &second).unwrap();
    let (digest, master) = score(&dir, &source);
    let shots = saved_edit(&dir);
    let moved = dir.out.join("moved.mkv");
    fs::rename(&second, &moved).unwrap();
    let mut child = studio(&dir);
    child.call_tool_ok(
        TOOL_OPEN_PROJECT,
        json_obj(vec![("path", s("cut.bssession"))]),
    );
    assert!(child.query(&["project"]).contains("cut.bssession"));
    song_state(&mut child, 1, 0);
    assert_eq!(audio_doc(&mut child), digest);
    let offline = child.run_verb_reply("media_footage", &[]);
    assert_eq!(field(&offline, "bound"), "3");
    assert!(
        offline.contains("Missing media file") && offline.contains("b.mkv"),
        "{offline}"
    );
    let before = dir.entries();
    let error = child.run_verb_failed("media_deliver", &["pcm.mov", RANGE[0], RANGE[1]]);
    assert!(
        error.contains("Missing media file") && error.contains("b.mkv"),
        "{error}"
    );
    assert_eq!(dir.entries(), before);
    fs::rename(moved, &second).unwrap();
    let online = child.run_verb_reply("media_footage", &[]);
    assert_eq!(field(&online, "bound"), "3");
    assert!(
        !online.contains("Missing") && online.contains("master.wav"),
        "{online}"
    );
    live_retry(&mut child, &dir, &shots, &master);
    for (name, codec) in [("pcm.mov", "pcm_s16le"), ("compressed.mp4", "aac")] {
        let report = child.run_verb_reply("media_deliver", &[name, RANGE[0], RANGE[1]]);
        check_movie(
            &dir.out.join(name),
            &report,
            codec,
            &master[FIRST..FIRST + 6000],
        );
    }
    assert_eq!(audio_doc(&mut child), digest);
    child.close();
    dir.assert_contained_in_out();
}

#[test]
fn accepted_long_import_survives_project_refusal_and_saves_once_as_a_song() {
    let dir = Scratch::new("av-long");
    fs::create_dir(&dir.out).unwrap();
    // Preserve the supplied take, padding with silence to exceed the existing
    // embedded-document capacity while staying within standalone song limits.
    let files = Files::new();
    let (path, _) = files.wave();
    let mut source = wav(&path);
    source.resize(12 * RATE, [0; 2]);
    fs::write(
        dir.out.join("long.wav"),
        mediaio::encode_pcm16_stereo_wav_bytes(RATE as u32, source.as_flattened()),
    )
    .unwrap();
    let mut child = studio(&dir);
    child.run_verb_ok("daw_open", &[]);
    let project = dir.out.join("initial.bssession");
    child.call_tool_ok(
        TOOL_SAVE_PROJECT,
        json_obj(vec![("path", s("initial.bssession"))]),
    );
    let initial = fs::read(&project).unwrap();
    child.run_verb_ok("daw_import", &["long.wav"]);
    song_state(&mut child, 1, 0);
    let error = child.run_verb_failed("query", &["project_docs"]);
    assert!(
        error.contains("audio_daw") && error.contains("embeddable limit"),
        "{error}"
    );
    let error = child.call_tool_failed(TOOL_SAVE_PROJECT, json_obj(vec![]));
    assert!(error.contains("embeddable limit"), "{error}");
    song_state(&mut child, 1, 0);
    child.run_verb_ok("daw_save", &["separate.daw"]);
    // A separate save cannot silently truncate or clear the workspace.
    let error = child.call_tool_failed(TOOL_SAVE_PROJECT, json_obj(vec![]));
    assert!(error.contains("embeddable limit"), "{error}");
    child.close();
    assert!(fs::read(&project).unwrap() == initial);
    let separate = fs::read(dir.out.join("separate.daw")).unwrap();
    let saved = Project::load(&separate).unwrap();
    assert_eq!(
        saved.strips().map(|(name, _)| name).collect::<Vec<_>>(),
        ["long"]
    );
    let bounce = saved.bounce(None).unwrap();
    let (rate, frames) = daw::decode_pcm16_wav(&bounce.master).unwrap();
    assert_eq!(rate as usize, RATE);
    scaled(&frames, &source, 1., 1.);
    let mut cold = studio(&dir);
    cold.run_verb_ok("daw_load", &["separate.daw"]);
    song_state(&mut cold, 1, 0);
    cold.close();
    dir.assert_contained_in_out();
}

#[test]
fn supplied_midi_and_tape_survive_a_real_child_and_offline_transport() {
    let dir = Scratch::new("av-midi");
    fs::create_dir(&dir.out).unwrap();
    fs::write(dir.out.join("take.daw"), SONG).unwrap();
    let mut child = studio(&dir);
    child.run_verb_ok("daw_load", &["take.daw"]);
    song_state(&mut child, 2, 1);
    let initial = audio_doc(&mut child);
    child.run_verb_ok("daw_play_offline", &[]);
    song_state(&mut child, 2, 1);
    child.run_verb_ok("daw_export", &["both"]);
    child.run_verb_ok("daw_track_mute", &["Keys", "on"]);
    assert_ne!(audio_doc(&mut child), initial);
    child.run_verb_ok("daw_export", &["tape"]);
    child.run_verb_ok("daw_undo", &[]);
    assert_eq!(audio_doc(&mut child), initial);
    child.run_verb_ok("daw_save", &["restored.daw"]);
    child.close();
    let reference: &[u8] =
        include_bytes!("../../../domains/audio/daw/tests/fixtures/v2_project.master.wav");
    assert!(fs::read(dir.out.join("both/master.wav")).unwrap() == reference);
    assert!(fs::read(dir.out.join("restored.daw")).unwrap() == SONG);
    let mut transport = DawWorkspace::new(1.).unwrap();
    transport
        .load_daw_file(&dir.out.join("restored.daw"))
        .unwrap();
    let report = transport.play_offline(4800, 256).unwrap();
    assert_eq!((report.driver.as_str(), report.frames), ("null", 4800));
    assert!(!report.clean_continuity);
    assert_eq!(
        transport.recording_state(),
        desktop_studio::daw_io::RecordState::Idle
    );
    eprintln!(
        "{} offline playback used {} for {} frames. Input remained idle. No hardware tested.",
        std::env::consts::OS,
        report.driver,
        report.frames
    );
    let keys = wav(&dir.out.join("both/stem-Keys.wav"));
    let tape = wav(&dir.out.join("both/stem-Tape.wav"));
    assert!(keys.iter().any(|p| *p != [0; 2]) && tape.iter().any(|p| *p != [0; 2]));
    scaled(&wav(&dir.out.join("tape/stem-Tape.wav")), &tape, 1., 0.);
    scaled(&wav(&dir.out.join("tape/stem-Keys.wav")), &keys, 0., 0.);
    // The supplied project stores master_gain = 0.8.
    scaled(&wav(&dir.out.join("tape/master.wav")), &tape, 0.8, 1.);
    dir.assert_contained_in_out();
}

// Use the same owned Linux CLAP fixture as daw_workspace_e2e. A song records
// plugin identity and state, but cannot install a plugin into another process.
#[cfg(target_os = "linux")]
#[test]
fn gain_insert_is_audible_on_the_midi_stem_and_missing_catalog_refuses_export() {
    use audio_dsp::plugin::resolve_clap_include_dir;
    let dir = Scratch::new("av-insert");
    fs::create_dir(&dir.out).unwrap();
    let plugin = dir.out.join("gain.so");
    let compiler = std::env::var("CC")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "cc".into());
    output(
        Command::new(compiler)
            .args([
                "-fPIC", "-shared", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-I",
            ])
            .arg(resolve_clap_include_dir().unwrap())
            .arg("-o")
            .arg(&plugin)
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../domains/audio/daw/tests/fixtures/daw_inserts.c"),
            ),
    );
    let mut ws = DawWorkspace::new(1.).unwrap();
    ws.load_daw_bytes(SONG).unwrap();
    ws.register_plugin_path(&plugin).unwrap();
    ws.push_insert("Keys", "broadsword.test.daw-gain", &[(1, 0.5)], vec![])
        .unwrap();
    let printed = dir.out.join("printed");
    ws.export_bounce_wavs(&printed, true).unwrap();
    let dry = Project::load(SONG).unwrap().bounce(None).unwrap();
    for (name, bytes) in dry.stems {
        let (_, original) = daw::decode_pcm16_wav(&bytes).unwrap();
        let processed = wav(&printed.join(format!("stem-{name}.wav")));
        scaled(
            &processed,
            &original,
            if name == "Keys" { 0.5 } else { 1. },
            1.,
        );
    }
    drop(ws);

    let mut cold = studio(&dir);
    cold.run_verb_ok("daw_load", &["printed/song.daw"]);
    let state = cold.query(&["daw"]);
    assert!(state.contains("midi=1 inserts=1 plugins=0"), "{state}");
    let original = audio_doc(&mut cold);
    let error = cold.run_verb_failed("daw_export", &["no-plugin"]);
    assert!(
        error.contains("missing discovered CLAP plugin")
            && error.contains("broadsword.test.daw-gain"),
        "{error}"
    );
    assert!(!dir.out.join("no-plugin").exists());
    assert_eq!(audio_doc(&mut cold), original);
    cold.run_verb_ok("daw_save", &["still-wet.daw"]);
    cold.close();

    let mut restored = DawWorkspace::new(1.).unwrap();
    restored.register_plugin_path(&plugin).unwrap();
    restored
        .load_daw_file(&dir.out.join("still-wet.daw"))
        .unwrap();
    assert!(restored.bounce().unwrap().master == fs::read(printed.join("master.wav")).unwrap());
    dir.assert_contained_in_out();
}

fn reels(root: &Path) {
    // A genuine tagged 104-frame Orchard reel (96 frames and both handles).
    // Reuse the small encoded file for each of the seven required slots.
    let plate = root.join("plate.yuv");
    let mut frame = vec![128; 768 * 432 * 3 / 2];
    frame[..768 * 432].fill(42);
    fs::write(&plate, frame).unwrap();
    let first = root.join("01.mp4");
    output(Command::new(resolve_studio_ffmpeg().unwrap())
        .args(["-v", "error", "-nostdin", "-n", "-stream_loop", "103",
            "-f", "rawvideo", "-pix_fmt", "yuv420p", "-s", "768x432", "-framerate", "24", "-i"])
        .arg(plate)
        .args(["-frames:v", "104", "-c:v", "libopenh264", "-threads", "1", "-rc_mode",
            "bitrate", "-allow_skip_frames", "0", "-b:v", "1M", "-g", "24",
            "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "iec61966-2-1",
            "-color_range", "tv", "-bsf:v",
            "h264_metadata=colour_primaries=1:transfer_characteristics=13:matrix_coefficients=1:video_full_range_flag=0"])
        .arg(&first));
    for n in 2..=7 {
        fs::copy(&first, root.join(format!("{n:02}.mp4"))).unwrap();
    }
}

#[test]
fn mix_controls_print_the_edited_score_and_cut_controls_preserve_it_on_reopen() {
    let dir = Scratch::new("av-mix-cut");
    fs::create_dir(&dir.out).unwrap();
    let files = Files::new();
    let (_, source) = files.wave();
    let mut project = Project::new(Time(TICKS_PER_SECOND)).unwrap();
    // Four isolated windows of the supplied take make the selected fader,
    // muted track and unchanged tracks distinguishable in the master.
    let names = ["KCK", "SNR", "BAS", "LED"];
    for (index, name) in names.iter().enumerate() {
        project
            .record(name, Time(index as i64 * TICKS_PER_SECOND / 10), &source)
            .unwrap();
    }
    let song = dir.out.join("offline.daw");
    fs::write(&song, project.save().unwrap()).unwrap();
    let mut app = App::new_cpu_preview();
    assert!(
        app.handle_event(HostEvent::SelectStudio(StudioId::Audio))
            .unwrap()
    );
    app.open_mix(&song).unwrap();
    for _ in 0..3 {
        press(&mut app, 92, 250);
    }
    press(&mut app, 149, 250); // LED -15%
    press(&mut app, 66, 278); // KCK mute
    press(&mut app, 242, 410); // refuse close with edits
    assert!(app.mode_status.contains("unsaved"), "{}", app.mode_status);
    let output_dir = dir.out.join("edited");
    assert!(
        app.handle_event(HostEvent::SelectStudio(StudioId::Dcc))
            .unwrap()
    );
    assert!(app.render_mix(&output_dir).is_err());
    assert!(!output_dir.exists());
    assert!(
        app.handle_event(HostEvent::SelectStudio(StudioId::Audio))
            .unwrap()
    );
    app.render_mix(&output_dir).unwrap();
    let master = wav(&output_dir.join("master.wav"));
    assert_eq!(master.len(), RATE);
    for (index, name) in names.iter().enumerate() {
        let gain = [0., 1., 1., 0.85][index];
        let range = index * source.len()..(index + 1) * source.len();
        scaled(&master[range.clone()], &source, gain, 1.);
        let stem = wav(&output_dir.join(format!("{name}.wav")));
        assert_eq!(stem.len(), RATE);
        scaled(&stem[range], &source, gain, 1.);
    }
    assert!(master[4 * source.len()..].iter().all(|p| *p == [0; 2]));
    drop(app);

    let mix_file = output_dir.join("mix.daw");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    app.open_mix(&mix_file).unwrap();
    let again = dir.out.join("again");
    app.render_mix(&again).unwrap();
    scaled(&wav(&again.join("master.wav")), &master, 1., 0.);
    // The cut editor requires exactly 28 seconds. Extend the saved song
    // with silence, leaving all takes, gains and start times unchanged.
    let mut score = Project::load(&fs::read(&mix_file).unwrap()).unwrap();
    score.set_duration(Time(28 * TICKS_PER_SECOND)).unwrap();
    let score = score.save().unwrap();
    let song = dir.out.join("score.daw");
    fs::write(&song, &score).unwrap();
    reels(&dir.out);
    let initial = dir.out.join("initial");
    Cut::new(&dir.out, &song).unwrap().save(&initial).unwrap();
    let old = fs::read_to_string(initial.join("cut.txt")).unwrap();
    assert!(
        app.handle_event(HostEvent::SelectStudio(StudioId::Media))
            .unwrap()
    );
    app.open_cut(&initial).unwrap();
    press(&mut app, 788, 159); // shot 5
    press(&mut app, 82, 323); // shorten the dissolve
    assert!(app.handle_event(HostEvent::Undo).unwrap());
    assert!(app.handle_event(HostEvent::Redo).unwrap());
    assert!(app.save_cut(&initial).is_err());
    let edited = dir.out.join("edit");
    app.save_cut(&edited).unwrap();
    drop(app);

    let mut cold = App::new_cpu_preview();
    cold.select_studio(StudioId::Media);
    cold.open_cut(&edited).unwrap();
    let copy = dir.out.join("copy");
    cold.save_cut(&copy).unwrap();
    assert_eq!(fs::read_to_string(initial.join("cut.txt")).unwrap(), old);
    assert!(old.contains("shot 5 96 8 "));
    assert_eq!(
        fs::read_to_string(copy.join("cut.txt")).unwrap(),
        old.replacen("shot 5 96 8 ", "shot 5 96 7 ", 1)
    );
    assert!(fs::read(copy.join("score.daw")).unwrap() == score);
    dir.assert_contained_in_out();
}
