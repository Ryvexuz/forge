//! Headless 9-studio save/reopen smoke matrix (IW1-G).
//!
//! For each of the 9 studios:
//! launch headless -> switch to studio -> perform a concrete studio edit ->
//! save `.bssession` to an isolated temp directory -> drop app -> reopen in a
//! fresh `DesktopStudioApp` -> compare survived state -> emit summary matrix.
//!
//! Persistence strictly asserted on `origin/main`:
//! - All 9 studios: session file written, parses with `StudioSessionData::from_text`,
//!   reopens cleanly with `active_studio` preserved and `core_copies == 0`.
//! - `ImageTexture`: committed 64x64 Habit paint canvas (`stroke_count`, `pixels`,
//!   `textures://hero/painted_albedo.png` in `AssetDb`).
//! - `Cad`: `solid_kind_idx` and `fillet_r_m`.
//! - `Media`: `playhead_sec`.
//! - `Audio`: `bpm`, `steps`, `track_muted`, `track_gain`, `master_fx`, `stereo_export`.
//! - `Geo`: `active_biome`, `sun_angle_idx`, `preset_idx`, `elevation_scale`,
//!   `loaded_dem_name`.
//!
//! - `SimAnalysis`: `preset_idx`, `load_kn`, `stiffness_gpa` (`sim_analysis` doc).
//! - `DevSelfHost`: scanned crate list and the dirty edit buffer (`dev_workspace` doc).
//! - `Eda`: active layer, routed copper and the `.bspcb2` board (`eda_board` doc).
//!
//! IW1-B documents, also required to survive:
//! - `dcc_stage` (`DccStageSession` scrub time + foot IK)
//! - `image_doc` (multi-layer `ImageDocument` layer count + name)
//! - `occt_cad_part` (OCCT B-rep STEP artifact + `last_step_bytes`; needs the
//!   native OCCT bridge)
//! - `media_workspace` (live `MediaWorkspace` + edited clip list)
//!
//! Every studio must report `DOC_SURVIVED=YES`: 9/9, no PARTIAL, no NO.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use compositor::ColorWheelsGrade;
use desktop_studio::DesktopStudioApp;
use desktop_studio::cad_workspace::{CadWorkspace, OcctBrepPreset};
use desktop_studio::eda_board_doc::EdaBoardDocument;
use desktop_studio::session::StudioSessionData;
use desktop_studio::studio_shell::{AudioMasterFx, StudioId};
use desktop_studio::viewport::STUDIO_ORDER;
use raster::layer::BlendMode;

const PAINT_SOURCE_URI: &str = "textures://hero/painted_albedo.png";

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path)
            .unwrap_or_else(|e| panic!("failed to create temp dir {}: {e}", path.display()));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocSurvival {
    Yes,
    Partial,
    No,
    NoIw1b,
}

impl DocSurvival {
    fn label(self) -> &'static str {
        match self {
            Self::Yes => "YES",
            Self::Partial => "PARTIAL",
            Self::No => "NO",
            Self::NoIw1b => "NO (IW1-B)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Iw1bStatus {
    Survived,
    Dropped,
    Skipped,
}

impl Iw1bStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Survived => "OK",
            Self::Dropped => "dropped",
            Self::Skipped => "skipped(no_occt)",
        }
    }
}

struct MatrixRow {
    studio: StudioId,
    edit: String,
    saved: bool,
    reopened: bool,
    doc_survived: DocSurvival,
    notes: String,
}

fn studio_slug(studio: StudioId) -> &'static str {
    match studio {
        StudioId::Dcc => "dcc",
        StudioId::ImageTexture => "image_texture",
        StudioId::Cad => "cad",
        StudioId::Media => "media",
        StudioId::Audio => "audio",
        StudioId::SimAnalysis => "sim_analysis",
        StudioId::DevSelfHost => "dev_self_host",
        StudioId::Eda => "eda",
        StudioId::Geo => "geo",
    }
}

fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx_eq_f64(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

fn create_synthetic_forge_root(root: &Path) -> Result<(), String> {
    let src_dir = root.join("core").join("smoke-crate").join("src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("create synthetic crate dir: {e}"))?;
    fs::write(
        root.join("core").join("smoke-crate").join("Cargo.toml"),
        "[package]\nname = \"smoke-crate\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .map_err(|e| format!("write synthetic Cargo.toml: {e}"))?;
    fs::write(src_dir.join("lib.rs"), "pub fn smoke() -> u32 { 42 }\n")
        .map_err(|e| format!("write synthetic lib.rs: {e}"))?;
    Ok(())
}

fn save_and_reopen(
    temp_dir: &Path,
    studio: StudioId,
    app: DesktopStudioApp,
) -> (PathBuf, DesktopStudioApp, StudioSessionData) {
    let session_path = temp_dir.join(format!("{}.bssession", studio_slug(studio)));
    app.save_session_to_path(&session_path)
        .unwrap_or_else(|e| panic!("{studio:?}: save_session_to_path failed: {e}"));
    drop(app);

    let raw = fs::read_to_string(&session_path)
        .unwrap_or_else(|e| panic!("{studio:?}: failed to read saved session: {e}"));
    assert!(!raw.is_empty(), "{studio:?}: saved session file is empty");
    StudioSessionData::from_text(&raw)
        .unwrap_or_else(|e| panic!("{studio:?}: saved session failed validation: {e}"));

    let mut reopened = DesktopStudioApp::new_cpu_preview();
    let loaded = reopened
        .load_session_from_path(&session_path)
        .unwrap_or_else(|e| panic!("{studio:?}: load_session_from_path failed: {e}"));
    assert_eq!(
        reopened.active_studio, studio,
        "{studio:?}: active_studio did not survive reopen"
    );
    assert_eq!(
        reopened.workspace.context.core_copies, 0,
        "{studio:?}: expected zero core copies on reopen"
    );
    (session_path, reopened, loaded)
}

fn run_dcc(temp_dir: &Path) -> (MatrixRow, Iw1bStatus) {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Dcc);
    assert_eq!(app.active_studio, StudioId::Dcc);

    let scrub_target = 0.50_f64;
    app.dcc_stage_scrub_pose(scrub_target)
        .expect("dcc_stage_scrub_pose");
    let ik_after = app
        .dcc_stage_toggle_foot_ik()
        .expect("dcc_stage_toggle_foot_ik");
    assert!(!ik_after, "expected default foot IK true -> false");

    let (_, reopened, _) = save_and_reopen(temp_dir, StudioId::Dcc, app);
    let stage_survived = reopened
        .workspace
        .interactive
        .dcc
        .session()
        .is_some_and(|s| {
            approx_eq_f64(s.state.scrub_time_sec, scrub_target, 1e-4)
                && s.state.foot_ik.enabled == ik_after
        });
    let notes = if stage_survived {
        "core=OK; IW1-B dcc_stage survived (scrub+foot_ik)".to_string()
    } else {
        let state_desc = match reopened.workspace.interactive.dcc.session() {
            None => "session=None".to_string(),
            Some(s) => format!(
                "scrub={:.2}s, foot_ik={}",
                s.state.scrub_time_sec, s.state.foot_ik.enabled
            ),
        };
        format!("core=OK; IW1-B dcc_stage dropped ({state_desc})")
    };

    (
        MatrixRow {
            studio: StudioId::Dcc,
            edit: "scrub=0.50s, foot_ik=off".to_string(),
            saved: true,
            reopened: true,
            doc_survived: if stage_survived {
                DocSurvival::Yes
            } else {
                DocSurvival::NoIw1b
            },
            notes,
        },
        if stage_survived {
            Iw1bStatus::Survived
        } else {
            Iw1bStatus::Dropped
        },
    )
}

fn run_image_texture(temp_dir: &Path) -> (MatrixRow, Iw1bStatus) {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    assert_eq!(app.active_studio, StudioId::ImageTexture);

    // Core 64x64 Habit canvas edit (persists on origin/main when committed to AssetDb).
    let pixels_before = app.workspace.interactive.paint.pixels.clone();
    app.workspace.interactive.paint.begin_stroke();
    app.workspace.interactive.paint.paint_dab(0.5, 0.5);
    assert_ne!(app.workspace.interactive.paint.pixels, pixels_before);
    let expected_pixels = app.workspace.interactive.paint.pixels.clone();
    let expected_strokes = app.workspace.interactive.paint.stroke_count;
    assert_eq!(expected_strokes, 1);
    app.workspace
        .interactive
        .paint
        .commit_to_asset_db(&mut app.workspace.context.doc.db)
        .expect("commit paint canvas to AssetDb");

    // IW1-B multi-layer ImageDocument edit (checked without failing on origin/main).
    let doc = app
        .workspace
        .interactive
        .ensure_image_doc(64, 64)
        .expect("ensure_image_doc");
    doc.add_layer("smoke_overlay", BlendMode::Normal, 0.75)
        .expect("add_layer smoke_overlay");
    assert_eq!(doc.layer_count(), 2);

    let (_, reopened, _) = save_and_reopen(temp_dir, StudioId::ImageTexture, app);

    // Strict assertions for main-branch paint persistence.
    assert_eq!(
        reopened.workspace.interactive.paint.stroke_count, expected_strokes,
        "ImageTexture: paint stroke_count did not survive reopen"
    );
    assert_eq!(
        reopened.workspace.interactive.paint.pixels, expected_pixels,
        "ImageTexture: paint pixels did not survive reopen"
    );
    assert!(
        reopened
            .workspace
            .context
            .doc
            .db
            .get_by_uri(PAINT_SOURCE_URI)
            .is_some(),
        "ImageTexture: committed paint source missing from AssetDb after reopen"
    );

    // Non-failing IW1-B check for multi-layer ImageDocument.
    let image_doc_survived = reopened
        .workspace
        .interactive
        .image_doc
        .as_ref()
        .is_some_and(|d| {
            d.layer_count() == 2 && d.layer(1).is_some_and(|l| l.name == "smoke_overlay")
        });
    let notes = if image_doc_survived {
        "core+paint_64=OK; IW1-B image_doc survived (2 layers)".to_string()
    } else {
        let count = reopened
            .workspace
            .interactive
            .image_doc
            .as_ref()
            .map_or(0, |d| d.layer_count());
        format!("core+paint_64=OK; IW1-B image_doc dropped (layers={count})")
    };

    (
        MatrixRow {
            studio: StudioId::ImageTexture,
            edit: "paint_dab + 2-layer image_doc".to_string(),
            saved: true,
            reopened: true,
            doc_survived: if image_doc_survived {
                DocSurvival::Yes
            } else {
                DocSurvival::Partial
            },
            notes,
        },
        if image_doc_survived {
            Iw1bStatus::Survived
        } else {
            Iw1bStatus::Dropped
        },
    )
}

fn run_cad(temp_dir: &Path) -> (MatrixRow, Iw1bStatus) {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Cad);
    assert_eq!(app.active_studio, StudioId::Cad);

    let initial_solid = app.workspace.interactive.cad.solid_kind_idx;
    app.workspace.interactive.cad.cycle_solid();
    app.workspace.interactive.cad.adjust_fillet(0.006);
    let expected_solid = app.workspace.interactive.cad.solid_kind_idx;
    let expected_fillet = app.workspace.interactive.cad.fillet_r_m;
    assert_ne!(expected_solid, initial_solid);

    // IW1-B OCCT B-rep CAD part check (gracefully record if native OCCT is unavailable).
    // The `"cad"` project document persists the active parametric OCCT part, so the
    // exported STEP must come from a live part installed on the app. The exported
    // asset itself is derived output: after reopen it must be reproducible from the
    // restored part, not stored in the project.
    let preset = OcctBrepPreset::BossFlangedPlate;
    let occt_result = app
        .workspace
        .interactive
        .cad
        .export_occt_brep_step_and_publish(preset, &mut app.workspace.context.doc)
        .and_then(|_| CadWorkspace::from_occt_brep_preset(preset, &app.workspace.interactive.cad))
        .and_then(|ws| {
            let step = ws.export_step_ap214()?;
            let part_id = ws.part_id().to_owned();
            app.set_cad_workspace(ws);
            Ok((part_id, step.counts, step.step_bytes.len()))
        });
    let occt_info = occt_result.map(|(part_id, counts, part_step_len)| {
        let exported = app.workspace.interactive.cad.last_step_bytes;
        assert_eq!(
            exported, part_step_len,
            "Cad: exported STEP and installed part disagree"
        );
        (part_id, counts, exported)
    });

    let (_, reopened, _) = save_and_reopen(temp_dir, StudioId::Cad, app);

    // Strict assertions for main-branch CAD parameter persistence.
    assert_eq!(
        reopened.workspace.interactive.cad.solid_kind_idx, expected_solid,
        "Cad: solid_kind_idx did not survive reopen"
    );
    assert!(
        approx_eq(
            reopened.workspace.interactive.cad.fillet_r_m,
            expected_fillet,
            1e-5
        ),
        "Cad: fillet_r_m expected {expected_fillet}, got {}",
        reopened.workspace.interactive.cad.fillet_r_m
    );

    let (occt_status, occt_note) = match occt_info {
        Ok((part_id, counts, bytes)) => {
            let restored = reopened.cad_workspace();
            let part_kept = restored.is_some_and(|ws| ws.part_id() == part_id);
            let step_counts = restored
                .and_then(|ws| ws.export_step_ap214().ok())
                .filter(|step| !step.step_bytes.is_empty())
                .map(|step| step.counts);
            let geometry_kept = step_counts == Some(counts);
            let metrics_kept =
                reopened.workspace.interactive.cad.last_step_bytes == bytes && bytes > 0;
            let survived = part_kept && geometry_kept && metrics_kept;
            let note = if survived {
                format!(
                    "IW1-B occt_cad_part survived ({part_id}, {} faces, {bytes}B)",
                    counts.faces
                )
            } else {
                format!(
                    "IW1-B occt_cad_part dropped (part={part_kept}, geometry={geometry_kept}, step_bytes={})",
                    reopened.workspace.interactive.cad.last_step_bytes
                )
            };
            (
                if survived {
                    Iw1bStatus::Survived
                } else {
                    Iw1bStatus::Dropped
                },
                note,
            )
        }
        Err(err) => {
            let short = if err.contains("libocct_c_bridge") {
                "native OCCT bridge not installed"
            } else {
                err.lines().next().unwrap_or("unavailable")
            };
            (
                Iw1bStatus::Skipped,
                format!("IW1-B occt_cad_part skipped ({short})"),
            )
        }
    };

    (
        MatrixRow {
            studio: StudioId::Cad,
            edit: format!("solid={expected_solid}, fillet={expected_fillet:.3} + OCCT"),
            saved: true,
            reopened: true,
            doc_survived: if occt_status == Iw1bStatus::Survived {
                DocSurvival::Yes
            } else {
                DocSurvival::Partial
            },
            notes: format!("core+cad_params=OK; {occt_note}"),
        },
        occt_status,
    )
}

fn run_media(temp_dir: &Path) -> (MatrixRow, Iw1bStatus) {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Media);
    assert_eq!(app.active_studio, StudioId::Media);

    let expected_playhead = 5.25_f32;
    app.workspace.interactive.media.scrub_to(expected_playhead);
    let dur_before = app.workspace.interactive.media.clips[0].duration_sec;
    app.workspace.interactive.media.trim_selected(1.5);
    let expected_clip_dur = app.workspace.interactive.media.clips[0].duration_sec;
    assert!(approx_eq(expected_clip_dur, dur_before + 1.5, 1e-4));

    let ws_open_res = app.open_media_workspace().and_then(|()| {
        let ws = app
            .media_workspace_mut()
            .ok_or_else(|| "media_workspace_mut returned None".to_string())?;
        ws.set_grade(ColorWheelsGrade {
            lift: [0.02, 0.0, 0.01],
            gamma: [1.1, 1.0, 0.95],
            gain: [1.05, 1.0, 0.92],
            saturation: 0.9,
            exposure_stops: 0.25,
        })
    });

    let (_, mut reopened, _) = save_and_reopen(temp_dir, StudioId::Media, app);

    // Strict assertion for main-branch playhead persistence.
    assert!(
        approx_eq(
            reopened.workspace.interactive.media.playhead_sec,
            expected_playhead,
            1e-4
        ),
        "Media: playhead_sec expected {expected_playhead}, got {}",
        reopened.workspace.interactive.media.playhead_sec
    );

    let ws_survived = reopened.media_workspace_mut().is_some();
    let clip_survived = approx_eq(
        reopened.workspace.interactive.media.clips[0].duration_sec,
        expected_clip_dur,
        1e-4,
    );
    let full_media_survived = ws_survived && clip_survived;
    let open_note = match ws_open_res {
        Ok(()) => format!(
            "ws_open={ws_survived}, clip0_dur={:.1}",
            reopened.workspace.interactive.media.clips[0].duration_sec
        ),
        Err(e) => format!("ws_open_err={e}"),
    };
    let notes = if full_media_survived {
        format!("core+playhead=OK; IW1-B media_workspace survived ({open_note})")
    } else {
        format!("core+playhead=OK; IW1-B media_workspace dropped ({open_note})")
    };

    (
        MatrixRow {
            studio: StudioId::Media,
            edit: "playhead=5.25s, trim+workspace".to_string(),
            saved: true,
            reopened: true,
            doc_survived: if full_media_survived {
                DocSurvival::Yes
            } else {
                DocSurvival::Partial
            },
            notes,
        },
        if full_media_survived {
            Iw1bStatus::Survived
        } else {
            Iw1bStatus::Dropped
        },
    )
}

fn run_audio(temp_dir: &Path) -> MatrixRow {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Audio);
    assert_eq!(app.active_studio, StudioId::Audio);

    let audio = &mut app.workspace.interactive.audio;
    audio.bpm = 138.0;
    audio.toggle_step(0, 1);
    audio.toggle_track_mute(2);
    audio.adjust_track_gain(0, -0.25);
    audio.toggle_stereo_export();
    let expected_fx = audio.cycle_master_fx();
    assert_eq!(expected_fx, AudioMasterFx::WarmDrive);

    let expected_bpm = audio.bpm;
    let expected_steps = audio.steps;
    let expected_muted = audio.track_muted;
    let expected_gain = audio.track_gain;
    let expected_stereo = audio.stereo_export;

    let (_, reopened, _) = save_and_reopen(temp_dir, StudioId::Audio, app);

    let got = &reopened.workspace.interactive.audio;
    assert!(
        approx_eq(got.bpm, expected_bpm, 1e-3),
        "Audio: bpm mismatch"
    );
    assert_eq!(got.steps, expected_steps, "Audio: steps mismatch");
    assert_eq!(
        got.track_muted, expected_muted,
        "Audio: track_muted mismatch"
    );
    assert_eq!(
        got.stereo_export, expected_stereo,
        "Audio: stereo_export mismatch"
    );
    assert_eq!(got.master_fx, expected_fx, "Audio: master_fx mismatch");
    for (i, (a, b)) in got.track_gain.iter().zip(expected_gain.iter()).enumerate() {
        assert!(
            approx_eq(*a, *b, 1e-3),
            "Audio: track_gain[{i}] expected {b}, got {a}"
        );
    }

    MatrixRow {
        studio: StudioId::Audio,
        edit: "bpm=138, step, mute, gain, fx".to_string(),
        saved: true,
        reopened: true,
        doc_survived: DocSurvival::Yes,
        notes: "core+pattern_state=OK (bpm/steps/mute/gain/fx/stereo)".to_string(),
    }
}

fn run_sim_analysis(temp_dir: &Path) -> MatrixRow {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    assert_eq!(app.active_studio, StudioId::SimAnalysis);

    app.workspace.interactive.sim.cycle_preset();
    app.workspace.interactive.sim.adjust_load(12.0);
    app.workspace.interactive.sim.adjust_stiffness(50.0);
    let expected_preset = app.workspace.interactive.sim.preset_idx;
    let expected_load = app.workspace.interactive.sim.load_kn;
    let expected_stiffness = app.workspace.interactive.sim.stiffness_gpa;

    let (_, reopened, _) = save_and_reopen(temp_dir, StudioId::SimAnalysis, app);

    let got = &reopened.workspace.interactive.sim;
    let survived = got.preset_idx == expected_preset
        && approx_eq(got.load_kn, expected_load, 1e-3)
        && approx_eq(got.stiffness_gpa, expected_stiffness, 1e-3);
    assert!(
        survived,
        "SimAnalysis: sim_analysis did not survive reopen (preset={}, load={}, E={})",
        got.preset_idx, got.load_kn, got.stiffness_gpa
    );

    MatrixRow {
        studio: StudioId::SimAnalysis,
        edit: "preset=1, load=24kN, E=250GPa".to_string(),
        saved: true,
        reopened: true,
        doc_survived: if survived {
            DocSurvival::Yes
        } else {
            DocSurvival::No
        },
        notes: if survived {
            "core+sim_state=OK".to_string()
        } else {
            format!(
                "core=OK; sim_state reset (preset={}, load={:.0}, E={:.0})",
                got.preset_idx, got.load_kn, got.stiffness_gpa
            )
        },
    }
}

fn run_dev_self_host(temp_dir: &Path) -> MatrixRow {
    let fake_forge = temp_dir.join("synthetic_forge");
    create_synthetic_forge_root(&fake_forge).expect("create synthetic forge root");

    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::DevSelfHost);
    assert_eq!(app.active_studio, StudioId::DevSelfHost);

    let dev = &mut app.workspace.interactive.dev;
    let scanned = dev
        .scan_workspace(&fake_forge)
        .expect("scan synthetic crate");
    assert_eq!(scanned, 1);
    dev.toggle_editing();
    dev.insert_char('/');
    dev.insert_char('/');
    dev.insert_char(' ');
    assert!(dev.dirty);

    let (_, reopened, _) = save_and_reopen(temp_dir, StudioId::DevSelfHost, app);

    let got = &reopened.workspace.interactive.dev;
    let has_smoke_crate = got.crates.iter().any(|c| c == "core/smoke-crate");
    let survived = has_smoke_crate
        && got.dirty
        && got
            .edit_lines
            .first()
            .is_some_and(|line| line.starts_with("// "));
    assert!(
        survived,
        "DevSelfHost: dev_workspace did not survive reopen (smoke_crate={has_smoke_crate}, dirty={})",
        got.dirty
    );

    MatrixRow {
        studio: StudioId::DevSelfHost,
        edit: "scan crate + edit buffer".to_string(),
        saved: true,
        reopened: true,
        doc_survived: if survived {
            DocSurvival::Yes
        } else {
            DocSurvival::No
        },
        notes: if survived {
            "core+dev_workspace=OK".to_string()
        } else {
            format!(
                "core=OK; dev workspace dropped (smoke_crate={has_smoke_crate}, dirty={})",
                got.dirty
            )
        },
    }
}

fn run_eda(temp_dir: &Path) -> MatrixRow {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    assert_eq!(app.active_studio, StudioId::Eda);

    let eda = &mut app.workspace.interactive.eda;
    eda.toggle_layer();
    let expected_layer = eda.active_layer;
    let trace_idx = 3 * eda.width + 4;
    assert!(eda.toggle_trace(4, 3));
    let expected_trace = eda.top_copper[trace_idx];
    let _ = eda.run_drc();

    let board_doc = EdaBoardDocument::reference_regulator_sensor_board()
        .expect("reference_regulator_sensor_board");
    app.set_eda_board_doc(Some(board_doc));

    let (_, reopened, _) = save_and_reopen(temp_dir, StudioId::Eda, app);

    let got = &reopened.workspace.interactive.eda;
    let copper_survived =
        got.active_layer == expected_layer && got.top_copper[trace_idx] == expected_trace;
    let board_survived = reopened.eda_board_doc().is_some();
    assert!(
        copper_survived,
        "Eda: copper did not survive reopen (layer={}, trace_kept={})",
        got.active_layer, got.top_copper[trace_idx]
    );
    assert!(
        board_survived,
        "Eda: .bspcb2 board document did not survive reopen"
    );

    let doc_survived = match (copper_survived, board_survived) {
        (true, true) => DocSurvival::Yes,
        (true, false) | (false, true) => DocSurvival::Partial,
        (false, false) => DocSurvival::No,
    };
    let notes = if copper_survived && board_survived {
        "core+eda_copper+board_doc=OK".to_string()
    } else {
        format!(
            "core=OK; eda dropped (layer={}, trace_kept={copper_survived}, board_doc={board_survived})",
            got.active_layer
        )
    };

    MatrixRow {
        studio: StudioId::Eda,
        edit: "layer=1, trace(4,3), board_doc".to_string(),
        saved: true,
        reopened: true,
        doc_survived,
        notes,
    }
}

fn run_geo(temp_dir: &Path) -> MatrixRow {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::Geo);
    assert_eq!(app.active_studio, StudioId::Geo);

    let expected_biome = app.cycle_biome();
    app.cycle_sun_angle();
    let expected_sun = app.sun_angle_idx;

    app.workspace.interactive.geo.cycle_preset();
    app.workspace.interactive.geo.adjust_elevation(6.0);
    let expected_preset = app.workspace.interactive.geo.preset_idx;
    let expected_elev = app.workspace.interactive.geo.elevation_scale;
    let expected_dem_name = app.workspace.interactive.geo.loaded_dem_name.clone();
    let level = app
        .workspace
        .interactive
        .geo
        .build_playable_level(&mut app.workspace.context.doc)
        .expect("build_playable_level");
    let level_uri = format!("geo://levels/{}.bslevel", level.name);

    let (_, reopened, _) = save_and_reopen(temp_dir, StudioId::Geo, app);

    // Strict assertions for main-branch Geo parameter persistence.
    assert_eq!(
        reopened.active_biome, expected_biome,
        "Geo: active_biome did not survive reopen"
    );
    assert_eq!(
        reopened.sun_angle_idx, expected_sun,
        "Geo: sun_angle_idx did not survive reopen"
    );
    let got = &reopened.workspace.interactive.geo;
    assert_eq!(
        got.preset_idx, expected_preset,
        "Geo: preset_idx did not survive reopen"
    );
    assert!(
        approx_eq(got.elevation_scale, expected_elev, 1e-4),
        "Geo: elevation_scale expected {expected_elev}, got {}",
        got.elevation_scale
    );
    assert_eq!(
        got.loaded_dem_name, expected_dem_name,
        "Geo: loaded_dem_name did not survive reopen"
    );

    let dem_asset_kept = reopened
        .workspace
        .context
        .doc
        .db
        .get_by_uri(&level_uri)
        .is_some();

    MatrixRow {
        studio: StudioId::Geo,
        edit: "biome, sun, preset=1, elev=20".to_string(),
        saved: true,
        reopened: true,
        doc_survived: DocSurvival::Yes,
        notes: format!("core+biome+sun+geo_params=OK; dem_asset_kept={dem_asset_kept}"),
    }
}

/// Prints the matrix and returns `(yes, partial, no)` survival counts.
fn print_matrix(rows: &[MatrixRow], iw1b_checks: &[(&str, Iw1bStatus)]) -> (usize, usize, usize) {
    println!();
    println!(
        "{:<13} | {:<31} | {:<5} | {:<8} | {:<12} | NOTES",
        "STUDIO", "EDIT", "SAVED", "REOPENED", "DOC_SURVIVED"
    );
    println!(
        "{:-<13}-+-{:-<31}-+-{:-<5}-+-{:-<8}-+-{:-<12}-+-{:-<48}",
        "", "", "", "", "", ""
    );
    for r in rows {
        println!(
            "{:<13} | {:<31} | {:<5} | {:<8} | {:<12} | {}",
            format!("{:?}", r.studio),
            r.edit,
            if r.saved { "YES" } else { "NO" },
            if r.reopened { "YES" } else { "NO" },
            r.doc_survived.label(),
            r.notes,
        );
    }

    let saved_count = rows.iter().filter(|r| r.saved).count();
    let reopened_count = rows.iter().filter(|r| r.reopened).count();
    let yes_count = rows
        .iter()
        .filter(|r| r.doc_survived == DocSurvival::Yes)
        .count();
    let partial_count = rows
        .iter()
        .filter(|r| r.doc_survived == DocSurvival::Partial)
        .count();
    let no_count = rows
        .iter()
        .filter(|r| matches!(r.doc_survived, DocSurvival::No | DocSurvival::NoIw1b))
        .count();
    let iw1b_ok = iw1b_checks
        .iter()
        .filter(|(_, st)| *st == Iw1bStatus::Survived)
        .count();
    let iw1b_detail = iw1b_checks
        .iter()
        .map(|(name, st)| format!("{name}={}", st.label()))
        .collect::<Vec<_>>()
        .join(", ");

    println!();
    println!(
        "SUMMARY: studios={}/9 saved={saved_count}/9 reopened={reopened_count}/9 doc_survived=YES:{yes_count} PARTIAL:{partial_count} NO:{no_count}",
        rows.len()
    );
    println!(
        "IW1-B CHECKS: {iw1b_ok}/{} ({iw1b_detail})",
        iw1b_checks.len()
    );
    (yes_count, partial_count, no_count)
}

#[test]
fn studio_smoke_matrix_all_nine_studios() {
    assert_eq!(STUDIO_ORDER.len(), 9);
    let temp = TempDirGuard::new("studio-smoke-matrix");

    let (dcc, dcc_iw1b) = run_dcc(temp.path());
    let (img, img_iw1b) = run_image_texture(temp.path());
    let (cad, cad_iw1b) = run_cad(temp.path());
    let (media, media_iw1b) = run_media(temp.path());
    let audio = run_audio(temp.path());
    let sim = run_sim_analysis(temp.path());
    let dev = run_dev_self_host(temp.path());
    let eda = run_eda(temp.path());
    let geo = run_geo(temp.path());

    let rows = vec![dcc, img, cad, media, audio, sim, dev, eda, geo];
    let iw1b_checks = [
        ("dcc_stage", dcc_iw1b),
        ("image_doc", img_iw1b),
        ("occt_cad_part", cad_iw1b),
        ("media_workspace", media_iw1b),
    ];

    let (yes_count, partial_count, no_count) = print_matrix(&rows, &iw1b_checks);

    assert_eq!(rows.len(), 9);
    assert!(rows.iter().all(|r| r.saved && r.reopened));
    // Every IW1-B document must survive save and reopen. A skipped OCCT part
    // means the native OCCT bridge is missing, which leaves CAD unverified.
    let not_survived: Vec<String> = iw1b_checks
        .iter()
        .filter(|(_, st)| *st != Iw1bStatus::Survived)
        .map(|(name, st)| format!("{name}={}", st.label()))
        .collect();
    assert!(
        not_survived.is_empty(),
        "IW1-B documents did not survive reopen: {not_survived:?}"
    );
    let failing: Vec<String> = rows
        .iter()
        .filter(|r| r.doc_survived != DocSurvival::Yes)
        .map(|r| format!("{:?}={} ({})", r.studio, r.doc_survived.label(), r.notes))
        .collect();
    assert!(
        failing.is_empty(),
        "studio documents did not survive: {failing:?}"
    );
    assert_eq!(
        (yes_count, partial_count, no_count),
        (9, 0, 0),
        "doc_survived must be YES:9 PARTIAL:0 NO:0"
    );
}
