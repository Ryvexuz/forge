use std::{fs, path::Path};

use crate::background_actions::StagingDir;
use crate::bridge_support::{self, PublishFailure};

use crate::app::package::StudioCliInputs;
use crate::studio_shell::StudioId;
use crate::{DesktopStudioApp, capability_pipeline};

/// Generates the twelve-file sample bundle using Studio defaults and demo paint.
pub fn export_deliverables_bundle(out_dir: &Path) -> Result<String, String> {
    export_deliverables_bundle_with_session(out_dir, None)
}

/// Builds a sample bundle from the saved interactive controls when supplied.
/// The generated hero, grid board and pattern have their own sources, independent
/// of imported meshes, authored PCB documents and recorded DAW tracks.
pub fn export_deliverables_bundle_with_session(
    out_dir: &Path,
    session: Option<&Path>,
) -> Result<String, String> {
    let out_dir = crate::session::storage::real_path(out_dir);
    let out_dir = bridge_support::validate_output_dir(&out_dir).map_err(|e| e.to_string())?;
    let mut app = DesktopStudioApp::new();
    app.load_cli_inputs(StudioCliInputs {
        session,
        ..Default::default()
    })?;

    // Use the same image, GLB and movie paths as direct exports. Keep them private
    // until all twelve results have been generated and checked.
    let scratch = StagingDir::create(StagingDir::path_beside(
        &std::env::temp_dir().join("bundle"),
        "deliverables",
    ))?;

    // 4.4 Image/Texture: painted hero albedo PNG (authored first so 4.3 GLB embeds it).
    // A saved project exports its own canvas, never the demo strokes.
    app.select_studio(StudioId::ImageTexture);
    if session.is_none() {
        app.workspace.interactive.paint.begin_stroke();
        app.workspace.interactive.paint.paint_dab(0.42, 0.48);
        app.workspace.interactive.paint.cycle_color();
        app.workspace.interactive.paint.begin_stroke();
        app.workspace.interactive.paint.paint_dab(0.58, 0.52);
    }
    // Let the normal image exporter composite an active layer document first.
    // The GLB below must embed the same paint pixels as this standalone PNG.
    let png_path = scratch.file("hero_albedo.png");
    let (_, png_len) = app.export_image_png_to_path(&png_path)?;
    let png_bytes = read_output(&png_path, png_len)?;

    // 4.3 DCC: stylized hero character rig binary glTF 2.0 with embedded painted albedo
    app.select_studio(StudioId::Dcc);
    let glb_path = scratch.file("hero_character.glb");
    let glb_len = app.export_dcc_hero_glb(&glb_path)?;
    let glb = read_output(&glb_path, glb_len)?;

    // 4.5 CAD: real brep-kernel STEP AP214 + binary STL + cam RS-274 G-code (+ backplot verification)
    app.select_studio(StudioId::Cad);
    let cad_cam = capability_pipeline::execute_real_cad_cam_bundle(
        &mut app.workspace.interactive.cad,
        &mut app.workspace.context.doc,
        live_link::MaterialSpec::aluminum_6061(),
    )?;
    let part_id = &cad_cam.cad.part_id;
    let step_txt = &cad_cam.cad.step_text;
    let stl_bytes = &cad_cam.stl_bytes;
    let nc_txt = &cad_cam.gcode_text;

    // 4.7 Audio: real audio-dsp multi-node MixerGraph stereo WAV soundtrack
    app.select_studio(StudioId::Audio);
    let audio_res = capability_pipeline::execute_real_audio_dsp_wav(
        &mut app.workspace.interactive.audio,
        &mut app.workspace.context.doc.db,
    )?;
    let wav_bytes = &audio_res.wav_bytes;
    let bpm = app
        .workspace
        .interactive
        .audio
        .bpm
        .clamp(40.0, 240.0)
        .round();

    // 4.6 Media: EDL + real muxed H.264/AAC MP4
    app.select_studio(StudioId::Media);
    let (_, edl_txt) = app
        .workspace
        .interactive
        .media
        .export_edl_and_publish(&mut app.workspace.context.doc)?;
    let mp4_path = scratch.file("reel_master.mp4");
    let mp4_len = app.export_media_mp4(&mp4_path, 30)?;
    let mp4 = read_output(&mp4_path, mp4_len)?;

    // 4.10 EDA: real eda-pcb DRC + RS-274X Gerber + Excellon drill
    app.select_studio(StudioId::Eda);
    let (_, gbr_txt, drl_txt) = capability_pipeline::execute_real_eda_gerber(
        &mut app.workspace.interactive.eda,
        &mut app.workspace.context.doc,
    )?;

    // 4.11 Geo: real gis-core DemGrid + WGS84/UTM provenance + contour SVG + BSLEVEL heightfield
    app.select_studio(StudioId::Geo);
    let geo_res = capability_pipeline::execute_real_geo_deliverable(
        &mut app.workspace.interactive.geo,
        &mut app.workspace.context.doc,
    )?;
    let level = &geo_res.level;
    let svg_txt = &geo_res.svg_text;
    let level_text = level.to_text().map_err(|e| e.to_string())?;
    app.verify_invariants()?;

    let step = format!("4.5-cad/{part_id}.step");
    let stl = format!("4.5-cad/{part_id}.stl");
    let nc = format!("4.5-cad/{part_id}.nc");
    let map = format!("4.11-geo/{}_map.svg", level.name);
    let files = [
        ("4.3-dcc/hero_character.glb", glb.as_slice()),
        ("4.4-image/hero_albedo.png", png_bytes.as_slice()),
        (&step, step_txt.as_bytes()),
        (&stl, stl_bytes.as_slice()),
        (&nc, nc_txt.as_bytes()),
        ("4.6-media/master.edl", edl_txt.as_bytes()),
        ("4.6-media/reel_master.mp4", mp4.as_slice()),
        ("4.7-audio/track_01_master.wav", wav_bytes.as_slice()),
        ("4.10-eda/ctrl_board.gbr", gbr_txt.as_bytes()),
        ("4.10-eda/ctrl_board.drl", drl_txt.as_bytes()),
        (&map, svg_txt.as_bytes()),
        ("4.11-geo/geo_terrain.bslevel", level_text.as_bytes()),
    ];
    // The private reel was written to scratch. Check every public name
    // against the loaded session before replacing any member of the set.
    let targets = files.each_ref().map(|&(name, _)| out_dir.join(name));
    app.export_sources()
        .check_outputs(targets.iter().map(std::path::PathBuf::as_path))?;
    // This headless app is private to the export and has no external DB to
    // adopt. Preserve the committed outcome if staging cleanup fails.
    let publication = bridge_support::publish_staged_dir_with_commit(&out_dir, &files, |_| {})
        .map_err(|failure| match failure {
            PublishFailure::Rejected(error)
            | PublishFailure::Restored(error)
            | PublishFailure::Retained { error, .. } => error.to_string(),
        })?;
    let source = if session.is_some() {
        "session controls"
    } else {
        "demo controls"
    };
    let mut report = format!(
        "deliverables: glb={}B png={}B step={}B stl={}B nc={}B cam_cuts={} cam_gouges={} wav={}B dsp_nodes={} edl={}B mp4={}B gbr={}B drl={}B svg={}B utm_zone={} core_copies={}",
        glb_len,
        png_bytes.len(),
        step_txt.len(),
        stl_bytes.len(),
        nc_txt.len(),
        cad_cam.backplot.cut_move_count,
        cad_cam.backplot.gouge_count,
        wav_bytes.len(),
        audio_res.graph_eval_order.len(),
        edl_txt.len(),
        mp4_len,
        gbr_txt.len(),
        drl_txt.len(),
        svg_txt.len(),
        geo_res.utm_zone,
        app.workspace.context.core_copies
    );
    report.push_str(&format!(
        "\n12-file sample bundle from {source}. PNG uses the paint canvas with any active image layers composited. GLB embeds it on a generated hero. \
         STEP, STL and NC use CAD preset {part_id}. WAV uses the four-beat pattern at {bpm} BPM. \
         EDL uses the clip list. MP4 records a 30-frame viewport preview with pattern audio. \
         Gerber and drill use the grid board. SVG and BSLEVEL use Geo preset {}. \
         Imported meshes, DAW takes and authored PCB documents remain separate.",
        level.name
    ));
    if let Some(warning) = publication.cleanup_warning {
        report.push_str(&format!("\nCleanup warning. {warning}"));
    }
    Ok(report)
}

fn read_output(path: &Path, expected: usize) -> Result<Vec<u8>, String> {
    let bytes = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    if bytes.is_empty() || bytes.len() != expected {
        return Err(format!("incomplete sample output {}", path.display()));
    }
    Ok(bytes)
}
