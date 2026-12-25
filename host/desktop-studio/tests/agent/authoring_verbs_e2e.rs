//! Creating, importing, editing and delivering work with script verbs alone.
//!
//! Every change to a document goes through `run_script_text`. The Rust API is
//! used only to write input files and to read results back.
//!
//! These tests need the native OCCT and FFmpeg libraries and the staged ffmpeg
//! tools. Without them they fail instead of passing unchecked.

use crate::scratch;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use desktop_studio::DesktopStudioApp as App;
use desktop_studio::cad_workspace::is_occt_available;
use desktop_studio::media_workspace::MediaWorkspaceConfig;
use mediaio::codec::{CodecRegistry, ColorMetadata, Rational, VideoCodec, VideoStreamConfig};
use mediaio::pipeline::MediaStreamWriter;
use mediaio::video::VideoFrame;
use mediaio::yuv::rgb_to_yuv_bt709_limited;
use mediaio::{export_rgba_png_bytes, limits::DecodeLimits, png::decode_png};

/// Default media clips: 1 is the first picture on screen, 3 is the music.
const PICTURE: u32 = 1;
const MUSIC: u32 = 3;
/// The one colour of the footage, unlike any generated picture.
const FOOTAGE: [u8; 3] = [200, 40, 160];

struct Dir(PathBuf);

impl Dir {
    /// The name has a space, so that every path in these scripts needs quotes.
    fn new() -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            "forge authoring verbs",
        ))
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

/// Runs `script` and returns the reply of its last line that has one.
#[track_caller]
fn run(app: &mut App, script: &str) -> String {
    let out = app
        .run_script_text(script)
        .unwrap_or_else(|e| panic!("{script}: {e}"));
    out.queries.last().map(|q| q.1.clone()).unwrap_or_default()
}

#[track_caller]
fn fail(app: &mut App, script: &str) -> String {
    match app.run_script_text(script) {
        Ok(out) => panic!("{script} succeeded: {out:?}"),
        Err(e) => e,
    }
}

/// The value of `key` in a `key=value;...` reply.
#[track_caller]
fn field<'a>(reply: &'a str, key: &str) -> &'a str {
    reply
        .split(';')
        .find_map(|pair| pair.split_once('=').filter(|(k, _)| *k == key))
        .unwrap_or_else(|| panic!("no {key} in {reply}"))
        .1
}

#[track_caller]
fn number(reply: &str, key: &str) -> f64 {
    field(reply, key).parse().unwrap()
}

/// One second of flat colour in lossless FFV1.
fn write_footage(path: &Path) {
    let (w, h) = (128, 72);
    let mut config = VideoStreamConfig::encode(VideoCodec::Ffv1, w, h, 24);
    config.time_base = Rational::new(1, 24);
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
    let [r, g, b] = FOOTAGE;
    let (y, u, v) = rgb_to_yuv_bt709_limited(r, g, b);
    for pts in 0..24 {
        writer
            .write_video_frame(&VideoFrame {
                width: w,
                height: h,
                y: vec![y; (w * h) as usize],
                u: vec![u; (w * h / 4) as usize],
                v: vec![v; (w * h / 4) as usize],
                pts,
            })
            .expect("write frame");
    }
    writer.finish().expect("finish video");
}

/// `seconds` of a steady stereo level at 48 kHz.
fn write_wav(path: &Path, seconds: usize, level: i16) {
    let samples = vec![level; seconds * 48_000 * 2];
    fs::write(
        path,
        mediaio::encode_pcm16_stereo_wav_bytes(48_000, &samples),
    )
    .unwrap();
}

/// Decodes `movie` with the staged ffmpeg.
fn decode(movie: &Path, args: &[&str]) -> Vec<u8> {
    let ffmpeg = desktop_studio::resolve_studio_ffmpeg().expect("staged ffmpeg");
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(movie)
        .args(args)
        .arg("-")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[test]
fn a_cad_part_is_created_edited_and_analysed_with_verbs_alone() {
    assert!(is_occt_available(), "this test needs the OCCT library");
    let dir = Dir::new();
    let mut app = App::new_cpu_preview();
    run(
        &mut app,
        &format!("project_save_as '{}'", dir.file("arm.bssession").display()),
    );
    let study = "cad_live_fem arm steel fix=z_min z_max=500:0:0 cells=12";
    assert!(fail(&mut app, study).contains("no CAD part is open"));

    run(&mut app, "cad_new occt_chamfered_block");
    let height = number(&run(&mut app, "cad_dimensions"), "h");
    let short = run(&mut app, study);
    assert!(
        app.mode_status.starts_with("approximate FEM arm: "),
        "{}",
        app.mode_status
    );

    let tall = 2.0 * height;
    run(&mut app, &format!("cad_edit h {tall}"));
    assert_eq!(number(&run(&mut app, "cad_dimensions"), "h"), tall);
    let long = run(&mut app, study);
    assert!(app.mode_status.contains("approximate"));
    // The same side load bends the taller block further.
    let bend = |reply: &str| number(reply, "max_displacement_mm");
    assert!(bend(&short) > 0.0, "{short}");
    assert!(bend(&long) > 1.5 * bend(&short), "{short} / {long}");
    assert!(number(&long, "approx_peak_mpa") > 0.0);
    assert!(run(&mut app, "query artifacts").contains("bad=0"));

    run(&mut app, "cad_undo");
    assert_eq!(number(&run(&mut app, "cad_dimensions"), "h"), height);
    run(&mut app, "cad_redo");
    assert_eq!(number(&run(&mut app, "cad_dimensions"), "h"), tall);

    // A refused edit changes nothing.
    let before = run(&mut app, "cad_dimensions");
    for line in [
        "cad_edit h -1",
        "cad_edit h NaN",
        "cad_edit h tall",
        "cad_edit nope 5",
        "cad_edit h",
        "cad_new occt_chamfered_block",
    ] {
        fail(&mut app, line);
        assert_eq!(run(&mut app, "cad_dimensions"), before, "{line}");
    }
    run(&mut app, "cad_close");
    assert!(fail(&mut app, "cad_dimensions").contains("no CAD part is open"));
    assert!(fail(&mut app, "cad_new cube").contains("occt_chamfered_block"));
}

#[test]
fn a_board_is_created_and_edited_with_verbs_alone() {
    let dir = Dir::new();
    let mut app = App::new_cpu_preview();
    run(
        &mut app,
        "switch_mode eda\n\
         eda_doc_new sensor 60 40\n\
         eda_doc_add_comp R1 0805 10k 1 2\n\
         eda_doc_add_comp R2 0805 22k 1 2\n\
         eda_doc_add_comp J1 HDR3 IO A:passive B C\n\
         eda_doc_add_net MID R1.2 R2.1\n\
         eda_doc_add_net VIN J1.A R1.1\n\
         eda_doc_connect_pin VIN J1.B\n\
         eda_doc_place R1 15 20 0 top\n\
         eda_doc_place R2 30 20 0 top\n\
         eda_doc_place J1 45 20 0 top\n\
         eda_doc_move R1 14 22\n\
         eda_doc_translate R1 1 -2\n\
         eda_doc_rotate R2 90\n\
         eda_doc_rotate_by R2 90\n\
         eda_doc_keepout 2 30 8 36 all\n\
         eda_doc_mounting_hole 5 5 3",
    );
    let board = app.eda_board_doc().expect("board");
    assert_eq!((board.width_mm, board.height_mm), (60.0, 40.0));
    let nets: Vec<_> = board
        .schematic
        .nets
        .iter()
        .map(|net| (net.name.as_str(), net.pins.len()))
        .collect();
    assert_eq!(nets, [("MID", 2), ("VIN", 3)]);
    let placed: Vec<_> = board
        .board
        .placements
        .iter()
        .map(|p| (p.refdes.as_str(), p.x_mm, p.y_mm, p.rotation_deg))
        .collect();
    assert_eq!(
        placed,
        [
            ("R1", 15.0, 20.0, 0.0),
            ("R2", 30.0, 20.0, 180.0),
            ("J1", 45.0, 20.0, 0.0)
        ]
    );
    assert_eq!(board.board.keepouts.len(), 1);
    assert_eq!(board.board.mounting_holes.len(), 1);

    let error = fail(&mut app, "eda_doc_move R9 1 1");
    assert!(error.contains("R9"), "{error}");
    let file = dir.file("sensor.bspcb2");
    let summary = run(&mut app, "query eda_doc");
    run(
        &mut app,
        &format!(
            "eda_doc_save '{0}'\neda_doc_new other 10 10\neda_doc_open '{0}'",
            file.display()
        ),
    );
    assert_eq!(app.eda_board_doc().unwrap().schematic.components.len(), 3);
    let revision = |s: &str| {
        s.split_whitespace()
            .find(|w| w.contains("rev"))
            .map(str::to_owned)
    };
    assert_eq!(
        revision(&run(&mut app, "query eda_doc")),
        revision(&summary)
    );
}

#[test]
fn audio_is_imported_mixed_and_exported_with_verbs_alone() {
    let dir = Dir::new();
    let wav = dir.file("Lead Vox #1.wav");
    write_wav(&wav, 1, 8_000);
    let mut app = App::new_cpu_preview();
    // Quoted, and as the unquoted rest of the line.
    run(
        &mut app,
        &format!(
            "daw_open\ndaw_import '{0}' # quoted\ndaw_import {0}",
            wav.display()
        ),
    );
    let song = app.daw_workspace().unwrap();
    assert_eq!(song.track_names(), ["Lead Vox #1", "Lead Vox #1_2"]);

    let out = dir.file("mix down");
    run(
        &mut app,
        &format!(
            "daw_track_gain \"Lead Vox #1\" 0.5\n\
             daw_track_mute 'Lead Vox #1_2' on\n\
             daw_export \"{}\"",
            out.display()
        ),
    );
    let song = app.daw_workspace().unwrap();
    assert_eq!(song.strip_gain("Lead Vox #1").unwrap(), Some(0.5));
    assert!(song.strip_mute("Lead Vox #1_2").unwrap());
    let wavs = fs::read_dir(&out)
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().extension() == Some("wav".as_ref()))
        .count();
    assert_eq!(wavs, 3, "the master and two stems");
    let master = fs::read(out.join("master.wav")).unwrap();
    let (_, master) = daw::decode_pcm16_wav(&master).unwrap();
    let level = i32::from(master[24_000][0]);
    assert!((level - 4_000).abs() <= 2, "half gain, one track: {level}");

    run(&mut app, "daw_track_mute 'Lead Vox #1_2' off\ndaw_bounce");
    assert!(run(&mut app, "query daw").contains("bounce=finished"));
    for line in [
        "daw_track_gain 'Lead Vox #1' loud",
        "daw_track_gain nobody 0.5",
        "daw_track_mute 'Lead Vox #1' maybe",
        "daw_track_gain ' ' 0.5",
        "daw_import ''",
        "daw_import",
        "daw_export",
        "daw_record now",
    ] {
        fail(&mut app, line);
    }
    let song = app.daw_workspace().unwrap();
    assert_eq!(song.track_names().len(), 2);
    assert_eq!(song.strip_gain("Lead Vox #1").unwrap(), Some(0.5));
}

#[test]
fn a_picture_is_imported_and_removed_with_verbs_alone() {
    let dir = Dir::new();
    let file = dir.file("red tile.png");
    let pixels = [220, 30, 20, 255].repeat(64 * 32);
    fs::write(&file, export_rgba_png_bytes(64, 32, &pixels).unwrap()).unwrap();
    let mut app = App::new_cpu_preview();
    let reply = run(&mut app, &format!("image_import '{}'", file.display()));
    assert!(
        reply.contains("red tile") && reply.contains("64x32"),
        "{reply}"
    );
    let layers = |app: &App| {
        let doc = app.workspace.interactive.image_doc.as_ref();
        doc.expect("layered image").layer_count()
    };
    assert_eq!(layers(&app), 2, "the base and the picture");
    run(&mut app, "image_import_undo");
    assert_eq!(layers(&app), 1);

    fail(&mut app, "image_import_undo");
    let text = dir.file("notes.png");
    fs::write(&text, b"not a picture").unwrap();
    for path in [text, dir.file("missing.png")] {
        fail(&mut app, &format!("image_import '{}'", path.display()));
        assert_eq!(layers(&app), 1);
    }
}

/// An app with footage written and bound to [`PICTURE`] and [`MUSIC`] by verbs.
fn bind_footage(app: &mut App, dir: &Dir) {
    let (picture, music) = (dir.file("shot one.mkv"), dir.file("music.wav"));
    write_footage(&picture);
    write_wav(&music, 2, 8_000);
    // Fails without the FFmpeg libraries, and so does the test.
    let bound = run(
        app,
        &format!("media_bind {PICTURE} '{}'", picture.display()),
    );
    assert_eq!(field(&bound, "size"), "128x72");
    run(app, &format!("media_bind {MUSIC} '{}'", music.display()));
    let listed = run(app, "media_footage");
    assert_eq!(field(&listed, "bound"), "2");
    assert!(listed.contains("shot one.mkv"), "{listed}");
}

/// The poster and mix that `media_live_delivery <name>` published for `film`.
fn delivered(dir: &Dir, name: &str) -> (Vec<u8>, Vec<u8>) {
    let folder = dir.file("film_artifacts/live/media").join(name);
    let read = |ending: &str| {
        let path = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|e| e == ending))
            .unwrap_or_else(|| panic!("no {ending} in {}", folder.display()));
        fs::read(path).unwrap()
    };
    (read("png"), read("wav"))
}

#[test]
fn live_delivery_plays_the_bound_footage() {
    let dir = Dir::new();
    let mut app = App::new_cpu_preview();
    run(
        &mut app,
        &format!(
            "switch_mode media\nproject_save_as '{}'",
            dir.file("film.bssession").display()
        ),
    );
    // A small output format keeps the render short. It holds no content.
    app.open_media_workspace_with(MediaWorkspaceConfig {
        width: 128,
        height: 72,
        ..MediaWorkspaceConfig::LIVE
    })
    .unwrap();
    assert_eq!(field(&run(&mut app, "media_footage"), "bound"), "0");
    run(&mut app, "media_live_delivery before");
    bind_footage(&mut app, &dir);
    run(&mut app, "media_live_delivery after");

    let footage_pixels = |png: &[u8]| {
        let poster = decode_png(png, &DecodeLimits::standard_4k()).unwrap();
        poster
            .data
            .chunks_exact(usize::from(poster.channels))
            .filter(|px| px.iter().zip(FOOTAGE).all(|(a, b)| a.abs_diff(b) <= 6))
            .count()
    };
    let (before_png, before_wav) = delivered(&dir, "before");
    let (after_png, after_wav) = delivered(&dir, "after");
    assert_eq!(footage_pixels(&before_png), 0);
    // The poster has a thumbnail of the bound clip.
    let hits = footage_pixels(&after_png);
    assert!(hits > 1_000, "{hits} footage pixels");
    // The music file holds one level, where the generated tone swings.
    let steady = |wav: &[u8]| {
        let (_, pcm) = daw::decode_pcm16_wav(wav).unwrap();
        let part = &pcm[24_000..24_400];
        assert!(part.iter().any(|frame| *frame != [0, 0]), "silent");
        part.iter().all(|frame| frame[0].abs_diff(part[0][0]) <= 2)
    };
    assert!(!steady(&before_wav));
    assert!(steady(&after_wav));

    // Unbinding goes back to the generated edit.
    let reply = run(&mut app, &format!("media_unbind {PICTURE}"));
    assert_eq!(field(&reply, "was_bound"), "true");
    run(&mut app, &format!("media_unbind {MUSIC}"));
    run(&mut app, "media_live_delivery again");
    let again = delivered(&dir, "again");
    assert!(again == (before_png, before_wav), "same picture and sound");
}

#[test]
fn a_finished_movie_plays_the_bound_footage() {
    let dir = Dir::new();
    let mut app = App::new_cpu_preview();
    bind_footage(&mut app, &dir);
    // MOV files hold uncompressed sound.
    let movie = dir.file("final cut.mov");
    let reply = run(
        &mut app,
        &format!("media_deliver '{}' 0 2", movie.display()),
    );
    assert_eq!(field(&reply, "frames"), "2");
    assert_eq!(field(&reply, "size"), "3840x2160");
    let pixels = decode(
        &movie,
        &["-vf", "scale=16:16", "-f", "rawvideo", "-pix_fmt", "rgb24"],
    );
    assert_eq!(pixels.len(), 2 * 16 * 16 * 3);
    for px in pixels.as_chunks::<3>().0 {
        assert!(
            px.iter().zip(FOOTAGE).all(|(a, b)| a.abs_diff(b) <= 6),
            "got {px:?}, want {FOOTAGE:?}"
        );
    }
    let sound = decode(&movie, &["-f", "s16le", "-ac", "2"]);
    let last = sound.last_chunk::<2>().unwrap();
    // The music clip plays at -4 dB.
    let want = 8_000.0 * 10f32.powf(-4.0 / 20.0);
    let got = f32::from(i16::from_le_bytes(*last));
    assert!((got - want).abs() < 40.0, "got {got}, want {want}");
}

#[test]
fn a_lost_file_stops_both_deliveries_before_they_write() {
    let dir = Dir::new();
    let mut app = App::new_cpu_preview();
    run(
        &mut app,
        &format!("project_save_as '{}'", dir.file("film.bssession").display()),
    );
    bind_footage(&mut app, &dir);
    fs::remove_file(dir.file("shot one.mkv")).unwrap();
    assert!(run(&mut app, "media_footage").contains("Missing media file"));
    let movie = dir.file("lost.mov");
    for line in [
        format!("media_deliver '{}' 0 2", movie.display()),
        "media_live_delivery lost".to_owned(),
    ] {
        let error = fail(&mut app, &line);
        assert!(error.contains("Missing media file"), "{error}");
    }
    assert!(!movie.exists());
    assert!(!dir.file("film_artifacts/live").exists());
}

#[test]
fn bad_media_arguments_are_refused() {
    let dir = Dir::new();
    let mut app = App::new_cpu_preview();
    for line in [
        "media_bind".to_owned(),
        "media_bind x y".to_owned(),
        format!("media_bind 999 '{}'", dir.file("a.mkv").display()),
        format!("media_bind {PICTURE} '{}'", dir.file("a.mkv").display()),
        "media_unbind 999".to_owned(),
        "media_footage all".to_owned(),
        "media_deliver".to_owned(),
    ] {
        fail(&mut app, &line);
    }
    assert_eq!(field(&run(&mut app, "media_footage"), "bound"), "0");
}

#[test]
fn help_answers_everywhere_and_changes_nothing() {
    let mut app = App::new_cpu_preview();
    let state = |app: &App| {
        (
            app.mode_status.clone(),
            app.active_studio,
            app.workspace.active_mode,
            app.project_is_dirty(),
            app.workspace.context.doc.db.asset_count(),
        )
    };
    let before = state(&app);
    let areas = run(&mut app, "help");
    assert!(areas.contains("cad (7)"), "{areas}");
    assert_eq!(
        run(&mut app, "help cad"),
        "cad verbs: cad_new, cad_dimensions, cad_edit, cad_undo, cad_redo, cad_part_export_step, cad_close"
    );
    let step = run(&mut app, "help cad_part_export_step");
    assert!(step.starts_with("cad_part_export_step <path>"), "{step}");
    let verb = run(&mut app, "help cad_live_fem # units?");
    assert!(verb.starts_with("cad_live_fem <name> <material>"), "{verb}");
    assert_eq!(
        run(&mut app, "help sim_fluid"),
        run(&mut app, "help fluid_sim_bridge")
    );
    let error = fail(&mut app, "help nope");
    assert!(error.contains("no area or verb is named 'nope'"), "{error}");
    assert_eq!(
        fail(&mut app, "help cad eda"),
        "script line 1: usage: help [area|verb]"
    );
    assert_eq!(state(&app), before);

    // The study panel holds other verbs, but not questions.
    run(&mut app, "switch_mode cad\nstudy_show");
    assert!(run(&mut app, "help study").contains("study_hide"));
    assert!(fail(&mut app, "cad_new occt_chamfered_block").contains("study_hide"));
}
