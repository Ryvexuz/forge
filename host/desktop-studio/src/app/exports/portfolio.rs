use std::path::Path;

use crate::app::package::StudioCliInputs;
use crate::studio_shell::StudioId;
use crate::{DesktopStudioApp, capability_pipeline};

/// Exports end-user studio deliverables across `4.5-cad`, `4.6-media`, `4.7-audio`, `4.10-eda`, and `4.11-geo`.
pub fn export_deliverables_bundle(out_dir: &Path) -> Result<String, String> {
    export_deliverables_bundle_with_session(out_dir, None)
}

/// Exports the deliverables of a saved project. Without a session the bundle
/// uses the built-in demo canvas.
pub fn export_deliverables_bundle_with_session(
    out_dir: &Path,
    session: Option<&Path>,
) -> Result<String, String> {
    let mut app = DesktopStudioApp::new();
    app.load_cli_inputs(StudioCliInputs {
        session,
        ..Default::default()
    })?;

    let dcc_dir = out_dir.join("4.3-dcc");
    let img_dir = out_dir.join("4.4-image");
    let cad_dir = out_dir.join("4.5-cad");
    let media_dir = out_dir.join("4.6-media");
    let audio_dir = out_dir.join("4.7-audio");
    let eda_dir = out_dir.join("4.10-eda");
    let geo_dir = out_dir.join("4.11-geo");
    for d in [
        &dcc_dir, &img_dir, &cad_dir, &media_dir, &audio_dir, &eda_dir, &geo_dir,
    ] {
        std::fs::create_dir_all(d)
            .map_err(|e| format!("failed to create deliverables dir {}: {e}", d.display()))?;
    }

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
    let png_bytes = app
        .workspace
        .interactive
        .paint
        .export_png_and_publish(&mut app.workspace.context.doc.db)?;
    std::fs::write(img_dir.join("hero_albedo.png"), &png_bytes).map_err(|e| e.to_string())?;

    // 4.3 DCC: stylized hero character rig binary glTF 2.0 with embedded painted albedo
    app.select_studio(StudioId::Dcc);
    let glb_len = app.export_dcc_hero_glb(&dcc_dir.join("hero_character.glb"))?;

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
    let step_path = cad_dir.join(format!("{part_id}.step"));
    let stl_path = cad_dir.join(format!("{part_id}.stl"));
    let nc_path = cad_dir.join(format!("{part_id}.nc"));
    std::fs::write(&step_path, step_txt.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::write(&stl_path, stl_bytes).map_err(|e| e.to_string())?;
    std::fs::write(&nc_path, nc_txt.as_bytes()).map_err(|e| e.to_string())?;

    // 4.7 Audio: real audio-dsp multi-node MixerGraph stereo WAV soundtrack
    app.select_studio(StudioId::Audio);
    let audio_res = capability_pipeline::execute_real_audio_dsp_wav(
        &mut app.workspace.interactive.audio,
        &mut app.workspace.context.doc.db,
    )?;
    let wav_bytes = &audio_res.wav_bytes;
    let wav_path = audio_dir.join("track_01_master.wav");
    std::fs::write(&wav_path, wav_bytes).map_err(|e| e.to_string())?;

    // 4.6 Media: EDL + real muxed H.264/AAC MP4
    app.select_studio(StudioId::Media);
    let (_, edl_txt) = app
        .workspace
        .interactive
        .media
        .export_edl_and_publish(&mut app.workspace.context.doc)?;
    std::fs::write(media_dir.join("master.edl"), edl_txt.as_bytes()).map_err(|e| e.to_string())?;
    let mp4_path = media_dir.join("reel_master.mp4");
    let mp4_len = app.export_media_mp4(&mp4_path, 30)?;

    // 4.10 EDA: real eda-pcb DRC + RS-274X Gerber + Excellon drill
    app.select_studio(StudioId::Eda);
    let (_, gbr_txt, drl_txt) = capability_pipeline::execute_real_eda_gerber(
        &mut app.workspace.interactive.eda,
        &mut app.workspace.context.doc,
    )?;
    std::fs::write(eda_dir.join("ctrl_board.gbr"), gbr_txt.as_bytes())
        .map_err(|e| e.to_string())?;
    std::fs::write(eda_dir.join("ctrl_board.drl"), drl_txt.as_bytes())
        .map_err(|e| e.to_string())?;

    // 4.11 Geo: real gis-core DemGrid + WGS84/UTM provenance + contour SVG + BSLEVEL heightfield
    app.select_studio(StudioId::Geo);
    let geo_res = capability_pipeline::execute_real_geo_deliverable(
        &mut app.workspace.interactive.geo,
        &mut app.workspace.context.doc,
    )?;
    let level = &geo_res.level;
    let svg_txt = &geo_res.svg_text;
    std::fs::write(
        geo_dir.join(format!("{}_map.svg", level.name)),
        svg_txt.as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    level
        .save_to_path(&geo_dir.join("geo_terrain.bslevel"))
        .map_err(|e| e.to_string())?;

    app.verify_invariants()?;
    Ok(format!(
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
    ))
}
