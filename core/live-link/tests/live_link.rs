use live_link::{FemAnalysisPayload, LiveDocument, LiveLinkError, MaterialSpec};

#[test]
fn cad_to_fem_to_game_preserves_physical_properties_exactly() {
    let mut doc = LiveDocument::new();
    let cad_part = doc
        .publish_cad_part("bracket_01", [0.4, 0.2, 0.1], MaterialSpec::aluminum_6061(), 256, 480)
        .expect("publish cad part");

    let expected_vol = 0.4 * 0.2 * 0.1;
    let expected_mass = expected_vol * 2700.0;
    assert!((cad_part.phys.mass_kg - expected_mass).abs() < 1e-12);

    let after_fem = doc
        .attach_fem_result(
            "bracket_01",
            FemAnalysisPayload {
                max_von_mises_pa: 64.0e6,
                safety_factor: 276.0e6 / 64.0e6,
                max_displacement_m: 1.2e-4,
                natural_freq_hz: 185.5,
            },
        )
        .expect("attach fem result");

    let body = doc.spawn_game_body("bracket_01").expect("spawn game rigid body");
    assert_eq!(body.source_asset, cad_part.asset_id);
    assert!((body.mass_kg - after_fem.phys.mass_kg).abs() < 1e-12);
    for axis in 0..3 {
        assert!((body.inertia_diag[axis] - after_fem.phys.inertia_diag[axis]).abs() < 1e-12);
    }
    assert!((body.friction_coeff - 0.35).abs() < 1e-12);
    assert!((body.restitution_coeff - 0.30).abs() < 1e-12);
    assert!((body.fem_safety_factor.unwrap() - (276.0 / 64.0)).abs() < 1e-9);
    assert_eq!(body.mesh_triangles, 480);
}

#[test]
fn atomic_transaction_rollback_restores_previous_state() {
    let mut doc = LiveDocument::new();
    let orig = doc
        .publish_cad_part("beam", [1.0, 0.1, 0.1], MaterialSpec::structural_steel(), 64, 96)
        .expect("initial beam");

    doc.begin_transaction();
    let edited = doc
        .publish_cad_part("beam", [2.0, 0.2, 0.2], MaterialSpec::aluminum_6061(), 64, 96)
        .expect("edited beam");
    assert!(edited.phys.mass_kg != orig.phys.mass_kg);
    doc.rollback_transaction().expect("rollback");

    let restored = doc.get_part("beam").expect("restored");
    assert_eq!(restored.revision, orig.revision);
    assert!((restored.phys.mass_kg - orig.phys.mass_kg).abs() < 1e-12);
    assert_eq!(restored.phys.material.name, orig.phys.material.name);
}

#[test]
fn rejects_invalid_physical_parameters() {
    let mut doc = LiveDocument::new();
    let mut bad_mat = MaterialSpec::structural_steel();
    bad_mat.poisson_ratio = 0.55;
    let err = doc
        .publish_cad_part("invalid_part", [1.0, 1.0, 1.0], bad_mat, 8, 12)
        .unwrap_err();
    assert!(matches!(err, LiveLinkError::InvalidPhysics(_)));
    assert_eq!(doc.part_count(), 0);
}

#[test]
fn playable_level_round_trip_and_hostile_rejections() {
    use live_link::level::{LevelEntity, LevelEntityKind, LevelError, PlayableLevel, SculptStamp};

    let mut lvl = PlayableLevel::new("habit_ridge");
    lvl.terrain_world_size = 96.0;
    lvl.terrain_height_scale = 12.0;
    lvl.player_spawn = [1.5, 6.0, 22.0];
    lvl.sculpt_stamps.push(SculptStamp {
        center: [4.0, 8.0, -3.0],
        radius: 6.5,
        delta_y: 2.25,
    });
    lvl.entities.push(LevelEntity {
        id: 1,
        name: "crystal_alpha".to_string(),
        kind: LevelEntityKind::Crystal,
        pos: [10.0, 5.0, -4.0],
        yaw: 0.25,
        speed: 0.0,
    });
    lvl.entities.push(LevelEntity {
        id: 2,
        name: "drone_sentry".to_string(),
        kind: LevelEntityKind::PatrolDrone,
        pos: [-8.0, 5.0, 6.0],
        yaw: 1.5,
        speed: 4.5,
    });

    let encoded = lvl.to_text().expect("serialize level");
    let decoded = PlayableLevel::from_text(&encoded).expect("parse level");
    let reencoded = decoded.to_text().expect("re-serialize level");
    assert_eq!(encoded, reencoded, "BSLEVEL serialization must be byte-deterministic");
    assert_eq!(decoded.sculpt_stamps.len(), 1);
    assert_eq!(decoded.entities.len(), 2);

    assert!(matches!(
        PlayableLevel::from_text("BADHDR 1\n"),
        Err(LevelError::InvalidHeader(_))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 99\nworld,x,96,10,0,0,0\n"),
        Err(LevelError::UnsupportedVersion(99))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nworld,x,NaN,10,0,0,0\n"),
        Err(LevelError::NonFinite(_))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nentity,1,crystal,a,0,0,0,0,0\n"),
        Err(LevelError::Malformed(_))
    ));
}

#[test]
fn esri_ascii_dem_converts_to_bslevel_round_trip_and_rejects_bad_rows() {
    use live_link::level::{LevelError, PlayableLevel};
    let dem_asc = "\
ncols 4
nrows 4
xllcorner 0.0
yllcorner 0.0
cellsize 25.0
NODATA_value -9999
100.0 110.0 120.0 100.0
110.0 180.0 200.0 115.0
105.0 160.0 175.0 110.0
100.0 110.0 120.0 105.0
";
    let lvl = PlayableLevel::from_esri_ascii_dem("alpine_dem", dem_asc, 96.0, 14.0)
        .expect("parse ESRI ASCII DEM");
    let hf = lvl.heightfield.as_ref().expect("heightfield populated");
    assert_eq!((hf.ncols, hf.nrows), (4, 4));
    assert!((hf.heights[0] - 0.0).abs() < 1e-4);
    assert!((hf.heights[6] - 14.0).abs() < 1e-4);

    let encoded = lvl.to_text().expect("serialize DEM BSLEVEL");
    let decoded = PlayableLevel::from_text(&encoded).expect("reload DEM BSLEVEL");
    let decoded_hf = decoded.heightfield.as_ref().expect("reloaded heightfield");
    assert_eq!(decoded_hf.ncols, 4);
    assert_eq!(decoded_hf.nrows, 4);
    for (a, b) in hf.heights.iter().zip(decoded_hf.heights.iter()) {
        assert!((a - b).abs() < 1e-5);
    }

    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nworld,x,96,10,0,0,0\nheightfield,2,2\nhf_row,0,1.0,2.0\n"),
        Err(LevelError::Malformed(_))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nworld,x,96,10,0,0,0\nheightfield,2,2\nhf_row,0,1.0,NaN\nhf_row,1,1.0,2.0\n"),
        Err(LevelError::NonFinite(_))
    ));
}

#[test]
fn level_biome_roundtrip_backward_compat_and_malformed_rejection() {
    use live_link::level::{LevelBiome, LevelError, PlayableLevel};

    let alpine = PlayableLevel::new("alpine_default");
    assert_eq!(alpine.biome, LevelBiome::Alpine);
    let alpine_text = alpine.to_text().expect("serialize alpine");
    assert!(
        !alpine_text.contains("biome,"),
        "Alpine biome must preserve byte-for-byte legacy serialization"
    );
    assert_eq!(
        PlayableLevel::from_text(&alpine_text).unwrap().biome,
        LevelBiome::Alpine
    );

    for (biome, expected_line) in [
        (LevelBiome::Forest, "biome,forest\n"),
        (LevelBiome::Volcanic, "biome,volcanic\n"),
    ] {
        let mut lvl = PlayableLevel::new("biome_test");
        lvl.biome = biome;
        let encoded = lvl.to_text().expect("serialize non-alpine");
        assert!(encoded.contains(expected_line));
        let decoded = PlayableLevel::from_text(&encoded).expect("roundtrip biome");
        assert_eq!(decoded.biome, biome);
        assert_eq!(decoded.to_text().unwrap(), encoded);
    }

    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nworld,x,96,10,0,0,0\nbiome,swamp\n"),
        Err(LevelError::Malformed(_))
    ));
    assert!(matches!(
        PlayableLevel::from_text("BSLEVEL 1\nworld,x,96,10,0,0,0\nbiome,forest\nbiome,volcanic\n"),
        Err(LevelError::Malformed(_))
    ));
}

#[test]
fn step_ap214_export_produces_valid_structure_and_rejects_bad_inputs() {
    use live_link::export_parametric_step_ap214;

    let step = export_parametric_step_ap214("motor_mount_v1", [0.24, 0.14, 0.08], 0.012)
        .expect("valid STEP AP214 export");
    assert!(step.starts_with("ISO-10303-21;\nHEADER;\n"));
    assert!(step.contains("AUTOMOTIVE_DESIGN"));
    assert!(step.contains("DATA;\n"));
    assert!(step.contains("MANIFOLD_SOLID_BREP('motor_mount_v1'"));
    assert!(step.contains("CLOSED_SHELL("));
    assert!(step.contains("ADVANCED_FACE("));
    assert!(step.trim_end().ends_with("ENDSEC;\nEND-ISO-10303-21;"));

    assert!(export_parametric_step_ap214("", [0.2, 0.2, 0.2], 0.01).is_err());
    assert!(export_parametric_step_ap214("bad", [0.0, 0.2, 0.2], 0.01).is_err());
    assert!(export_parametric_step_ap214("bad", [f32::NAN, 0.2, 0.2], 0.01).is_err());
    assert!(export_parametric_step_ap214("bad", [0.2, 0.1, 0.08], 0.04).is_err());
    assert!(export_parametric_step_ap214("bad", [0.2, 0.1, 0.08], -0.01).is_err());
}

#[test]
fn synthetic_dem_presets_parse_via_from_esri_ascii_dem_and_reject_invalid() {
    use live_link::{PlayableLevel, generate_synthetic_dem_ascii};

    for preset in ["alpine_ridge", "volcanic_caldera", "river_canyon"] {
        let asc = generate_synthetic_dem_ascii(preset, 17, 42).expect("generate DEM");
        assert!(asc.starts_with("ncols 17\nnrows 17\n"));
        let lvl = PlayableLevel::from_esri_ascii_dem(preset, &asc, 96.0, 16.0)
            .expect("parse generated DEM");
        let hf = lvl.heightfield.as_ref().expect("heightfield present");
        assert_eq!((hf.ncols, hf.nrows), (17, 17));
        let min_h = hf.heights.iter().copied().fold(f32::INFINITY, f32::min);
        let max_h = hf.heights.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(min_h >= -1e-4 && max_h <= 16.0 + 1e-4);
        assert!(max_h - min_h > 10.0, "preset {preset} must have real relief");
    }

    assert!(generate_synthetic_dem_ascii("unknown_dem", 16, 1).is_err());
    assert!(generate_synthetic_dem_ascii("alpine_ridge", 1, 1).is_err());
}

#[test]
fn pcm16_wav_encoder_writes_valid_riff_header_and_samples() {
    use live_link::encode_pcm16_wav_bytes;

    let samples: Vec<i16> = vec![0, 1234, -2468, 32767, -32768];
    let wav = encode_pcm16_wav_bytes(22_050, &samples);
    assert_eq!(wav.len(), 44 + samples.len() * 2);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(
        u32::from_le_bytes(wav[4..8].try_into().unwrap()),
        36 + (samples.len() * 2) as u32
    );
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");
    assert_eq!(u32::from_le_bytes(wav[16..20].try_into().unwrap()), 16);
    assert_eq!(u16::from_le_bytes(wav[20..22].try_into().unwrap()), 1); // PCM
    assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1); // mono
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 22_050);
    assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 44_100);
    assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 2);
    assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
    assert_eq!(&wav[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes(wav[40..44].try_into().unwrap()),
        (samples.len() * 2) as u32
    );

    for (idx, &expected) in samples.iter().enumerate() {
        let off = 44 + idx * 2;
        let decoded = i16::from_le_bytes([wav[off], wav[off + 1]]);
        assert_eq!(decoded, expected);
    }
}

#[test]
fn edl_and_pcb_gerber_excellon_exports_produce_valid_formats_and_reject_invalid() {
    use live_link::{
        EdlClipSpec, export_edl_text, export_pcb_excellon_drl, export_pcb_gerber_rs274x,
    };

    let clips = [
        EdlClipSpec {
            name: "INTRO_SHOT",
            track: "V",
            start_sec: 0.0,
            duration_sec: 3.5,
            gain_db: 0.0,
        },
        EdlClipSpec {
            name: "AMBIENT_BED",
            track: "A",
            start_sec: 1.0,
            duration_sec: 5.0,
            gain_db: -3.5,
        },
    ];
    let edl = export_edl_text("BROADSWORD_REEL", &clips).expect("valid EDL export");
    assert!(edl.starts_with("TITLE: BROADSWORD_REEL\n"));
    assert!(edl.contains("001  REEL001"));
    assert!(edl.contains("* FROM CLIP NAME: INTRO_SHOT"));
    assert!(edl.contains("* GAIN DB: -3.50"));

    assert!(export_edl_text("", &clips).is_err());
    assert!(export_edl_text("EMPTY", &[]).is_err());
    assert!(
        export_edl_text(
            "BAD",
            &[EdlClipSpec {
                name: "ZERO",
                track: "V",
                start_sec: 0.0,
                duration_sec: 0.0,
                gain_db: 0.0,
            }],
        )
        .is_err()
    );

    let pads = [(2, 2), (13, 2)];
    let traces = [(3, 2, 0), (4, 2, 0), (5, 7, 1)];
    let gbr = export_pcb_gerber_rs274x("MAIN_CTRL", 16, 10, 2.54, &pads, &traces, 0)
        .expect("valid RS-274X export");
    assert!(gbr.contains("%FSLAX34Y34*%"));
    assert!(gbr.contains("%MOMM*%"));
    assert!(gbr.contains("%ADD10C,0.8000*%"));
    assert!(gbr.contains("D03*"));
    assert!(gbr.contains("D01*"));
    assert!(gbr.ends_with("M02*\n"));

    let drl = export_pcb_excellon_drl(&pads, 2.54).expect("valid Excellon drill export");
    assert!(drl.starts_with("M48\nMETRIC,TZ\nT1C0.400\n%\n"));
    assert!(drl.ends_with("M30\n"));

    assert!(export_pcb_gerber_rs274x("", 16, 10, 2.54, &pads, &traces, 0).is_err());
    assert!(export_pcb_gerber_rs274x("BAD", 0, 10, 2.54, &pads, &traces, 0).is_err());
    assert!(export_pcb_excellon_drl(&pads, 0.0).is_err());
}

#[test]
fn binary_stl_and_contour_svg_exports_validate_and_reject_bad_inputs() {
    use live_link::{export_binary_stl_bytes, export_dem_contour_svg};

    let positions = [
        [0.0_f32, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
    ];
    let indices = [[0, 1, 2], [0, 1, 3]];
    let stl = export_binary_stl_bytes("bracket", &positions, &indices).expect("valid STL export");
    assert_eq!(stl.len(), 84 + indices.len() * 50);
    assert_eq!(u32::from_le_bytes(stl[80..84].try_into().unwrap()), 2);
    // Triangle 0 normal in XY plane -> [0, 0, 1]
    let nz = f32::from_le_bytes(stl[92..96].try_into().unwrap());
    assert!((nz - 1.0).abs() < 1e-5, "nz={nz}");

    assert!(export_binary_stl_bytes("empty", &positions, &[]).is_err());
    assert!(export_binary_stl_bytes("oob", &positions, &[[0, 1, 9]]).is_err());
    assert!(
        export_binary_stl_bytes("nan", &[[f32::NAN, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], &[[0, 1, 2]])
            .is_err()
    );

    let heights = vec![
        0.0, 2.0, 4.0, 6.0,
        2.0, 5.0, 8.0, 9.0,
        4.0, 7.0, 10.0, 11.0,
        6.0, 8.0, 11.0, 14.0,
    ];
    let svg = export_dem_contour_svg("alpine_ridge", 4, 4, &heights, "alpine")
        .expect("valid contour SVG");
    assert!(svg.starts_with("<svg "));
    assert!(svg.contains("<line "));
    assert!(svg.contains("alpine_ridge [alpine]"));
    assert!(svg.trim_end().ends_with("</svg>"));

    assert!(export_dem_contour_svg("", 4, 4, &heights, "alpine").is_err());
    assert!(export_dem_contour_svg("small", 1, 4, &heights[..4], "alpine").is_err());
    assert!(export_dem_contour_svg("mismatch", 4, 4, &heights[..8], "alpine").is_err());
}

#[test]
fn png_and_glb_exporters_emit_valid_headers_and_reject_bad_inputs() {
    use live_link::{export_glb_bytes, export_rgba_png_bytes};

    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 255,
        0, 0, 255, 255, 255, 255, 255, 255,
    ];
    let png = export_rgba_png_bytes(2, 2, &rgba).expect("valid 2x2 PNG");
    assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    assert_eq!(&png[12..16], b"IHDR");
    assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
    assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
    assert!(png.windows(4).any(|w| w == b"IDAT"));
    assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");

    assert!(export_rgba_png_bytes(0, 2, &rgba).is_err());
    assert!(export_rgba_png_bytes(2, 2, &rgba[..4]).is_err());

    let positions = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    let normals = [[0.0, 0.0, 1.0]; 3];
    let colors = [[1.0, 0.5, 0.25]; 3];
    let indices = [[0, 1, 2]];
    let glb = export_glb_bytes("hero_rig", &positions, &normals, &colors, &indices)
        .expect("valid glTF 2.0 GLB");
    assert_eq!(&glb[0..4], b"glTF");
    assert_eq!(u32::from_le_bytes(glb[4..8].try_into().unwrap()), 2);
    assert_eq!(
        u32::from_le_bytes(glb[8..12].try_into().unwrap()) as usize,
        glb.len()
    );
    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    assert_eq!(&glb[16..20], b"JSON");
    let json_str = std::str::from_utf8(&glb[20..20 + json_len]).unwrap();
    assert!(json_str.contains("\"version\":\"2.0\""));
    assert!(json_str.contains("\"POSITION\""));
    assert!(json_str.contains("\"NORMAL\""));
    assert!(json_str.contains("\"COLOR_0\""));

    assert!(export_glb_bytes("", &positions, &normals, &colors, &indices).is_err());
    assert!(export_glb_bytes("bad", &positions, &normals[..2], &colors, &indices).is_err());
    assert!(export_glb_bytes("bad", &positions, &normals, &colors, &[[0, 1, 8]]).is_err());
}

#[test]
fn glb_textured_export_and_import_round_trip_and_hostile_rejections() {
    use live_link::{export_glb_textured_bytes, export_rgba_png_bytes, import_glb_mesh_bytes};

    let rgba = vec![
        255, 40, 20, 255, 20, 220, 40, 255, 30, 80, 240, 255, 240, 240, 240, 255,
    ];
    let png = export_rgba_png_bytes(2, 2, &rgba).expect("valid PNG");
    let positions = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.5, 1.0, 0.25]];
    let normals = [[0.0, 0.2425356, 0.9701425]; 3];
    let colors = [[0.9, 0.2, 0.1], [0.1, 0.8, 0.3], [0.2, 0.4, 0.95]];
    let uvs = [[0.0, 0.0], [1.0, 0.0], [0.5, 1.0]];
    let indices = [[0, 1, 2]];

    let glb = export_glb_textured_bytes(
        "hero_tex_mesh",
        &positions,
        &normals,
        &colors,
        &uvs,
        &indices,
        Some(&png),
    )
    .expect("valid textured GLB");

    let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let json_str = std::str::from_utf8(&glb[20..20 + json_len]).unwrap();
    assert!(json_str.contains("\"baseColorTexture\":{\"index\":0}"));
    assert!(json_str.contains("\"mimeType\":\"image/png\""));
    assert!(json_str.contains("\"TEXCOORD_0\":3"));

    let decoded = import_glb_mesh_bytes(&glb).expect("GLB import round-trip");
    assert_eq!(decoded.name, "hero_tex_mesh");
    assert_eq!(decoded.positions, positions);
    assert_eq!(decoded.normals, normals);
    assert_eq!(decoded.colors, colors);
    assert_eq!(decoded.indices, indices);

    assert!(
        export_glb_textured_bytes(
            "bad_png",
            &positions,
            &normals,
            &colors,
            &uvs,
            &indices,
            Some(b"NOT_A_PNG")
        )
        .is_err()
    );
    assert!(import_glb_mesh_bytes(b"short").is_err());
    let mut bad_magic = glb.clone();
    bad_magic[0..4].copy_from_slice(b"NOPE");
    assert!(import_glb_mesh_bytes(&bad_magic).is_err());
    assert!(import_glb_mesh_bytes(&glb[..glb.len() - 4]).is_err());
}

#[test]
fn parametric_gcode_exporter_emits_valid_rs274_and_rejects_bad_inputs() {
    use live_link::export_parametric_gcode;

    let nc = export_parametric_gcode("filleted_bracket", [0.24, 0.14, 0.08], 0.012)
        .expect("valid RS-274 G-code");
    assert!(nc.contains("(BROADSWORD CAM 2.5D: filleted_bracket)"));
    assert!(nc.contains("G21"));
    assert!(nc.contains("G90"));
    assert!(nc.contains("M3 S12000"));
    assert!(nc.contains("G1 "));
    assert!(nc.contains("G3 "));
    assert!(nc.contains("M5"));
    assert!(nc.trim_end().ends_with("M30"));

    assert!(export_parametric_gcode("", [0.24, 0.14, 0.08], 0.01).is_err());
    assert!(export_parametric_gcode("zero", [0.0, 0.14, 0.08], 0.01).is_err());
    assert!(export_parametric_gcode("big_r", [0.24, 0.14, 0.08], 0.05).is_err());
}

#[test]
fn stereo_pcm16_wav_header_and_interleaved_channels_round_trip() {
    use live_link::encode_pcm16_stereo_wav_bytes;

    let samples = [1000_i16, -2000_i16, 3500_i16, -4500_i16, 12345_i16];
    // Odd trailing sample (12345) should be truncated so frame count is integer.
    let wav = encode_pcm16_stereo_wav_bytes(44_100, &samples);
    assert_eq!(wav.len(), 44 + 4 * 2);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");
    assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 2);
    assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 44_100);
    assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 44_100 * 4);
    assert_eq!(u16::from_le_bytes(wav[32..34].try_into().unwrap()), 4);
    assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
    assert_eq!(&wav[36..40], b"data");
    assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 8);
    assert_eq!(i16::from_le_bytes(wav[44..46].try_into().unwrap()), 1000);
    assert_eq!(i16::from_le_bytes(wav[46..48].try_into().unwrap()), -2000);
    assert_eq!(i16::from_le_bytes(wav[48..50].try_into().unwrap()), 3500);
    assert_eq!(i16::from_le_bytes(wav[50..52].try_into().unwrap()), -4500);
}

#[test]
fn typed_units_and_spatial_frame_prevent_mm_to_m_and_zup_to_yup_errors() {
    use live_link::{LengthUnit, OriginConvention, SpatialFrame, UpAxis};

    let cad = SpatialFrame::cad_brep();
    assert_eq!(cad.unit, LengthUnit::Millimeters);
    assert_eq!(cad.up_axis, UpAxis::ZUp);
    assert_eq!(cad.origin, OriginConvention::CornerMin);

    let rb = SpatialFrame::rigid_body();
    assert_eq!(rb.unit, LengthUnit::Meters);
    assert_eq!(rb.up_axis, UpAxis::YUp);
    assert_eq!(rb.origin, OriginConvention::Centered);

    // 100 mm x 50 mm x 25 mm Z-up corner box -> 0.100 m x 0.025 m x 0.050 m Y-up centered
    let dims_mm = [100.0, 50.0, 25.0];
    let dims_m = cad.convert_dimensions(rb, dims_mm).unwrap();
    assert!((dims_m[0] - 0.100).abs() < 1e-12);
    assert!((dims_m[1] - 0.025).abs() < 1e-12);
    assert!((dims_m[2] - 0.050).abs() < 1e-12);

    let half_ext = cad.box_half_extents_m_yup(dims_mm).unwrap();
    assert!((half_ext[0] - 0.050).abs() < 1e-12);
    assert!((half_ext[1] - 0.0125).abs() < 1e-12);
    assert!((half_ext[2] - 0.025).abs() < 1e-12);

    // Corner-at-origin centroid [50, 25, 12.5] mm maps to [0, 0, 0] m in rigid_body frame.
    let com_rb = cad.convert_point(rb, [50.0, 25.0, 12.5], Some(dims_mm)).unwrap();
    for c in com_rb {
        assert!(c.abs() < 1e-12, "expected centered CoM 0, got {com_rb:?}");
    }
    // Top corner [100, 50, 25] mm maps to [+0.05, +0.0125, -0.025] m in Y-up (-90 deg about X).
    let top_rb = cad.convert_point(rb, [100.0, 50.0, 25.0], Some(dims_mm)).unwrap();
    assert!((top_rb[0] - 0.050).abs() < 1e-12);
    assert!((top_rb[1] - 0.0125).abs() < 1e-12);
    assert!((top_rb[2] + 0.025).abs() < 1e-12);

    // Stress conversion: 200 GPa = 200e9 Pa = 200e3 N/mm^2 (MPa).
    let e_pa = 200.0e9;
    let e_mpa = LengthUnit::Millimeters.pascals_to_unit_stress(e_pa);
    assert!((e_mpa - 200_000.0).abs() < 1e-6);
    assert!((LengthUnit::Millimeters.stress_to_pascals(e_mpa) - e_pa).abs() < 1e-3);

    // Negative control: publish 100 mm cube via SpatialFrame::cad_brep() and verify
    // rigid mass matches rho * V within 0.1% (catching any 10^9x mm-as-m bug).
    let mut doc = LiveDocument::new();
    let mat = MaterialSpec::structural_steel();
    let rec = doc
        .publish_cad_part_in_frame("cube_100mm", [100.0, 100.0, 100.0], cad, mat.clone(), 8, 12)
        .unwrap();
    assert!((rec.dimensions_m[0] - 0.100).abs() < 1e-12);
    let expected_vol_m3 = 0.100 * 0.100 * 0.100;
    let expected_mass_kg = expected_vol_m3 * mat.density_kg_m3;
    let rel_mass_err = (rec.phys.mass_kg - expected_mass_kg).abs() / expected_mass_kg;
    assert!(rel_mass_err < 1e-3, "mass error {rel_mass_err} >= 0.1%");

    let body = doc.spawn_game_body("cube_100mm").unwrap();
    assert_eq!(body.unit, LengthUnit::Meters);
    assert_eq!(body.up_axis, UpAxis::YUp);
    assert!((body.half_extents_m[0] - 0.050).abs() < 1e-12);
    assert!((body.mass_kg - expected_mass_kg).abs() < 1e-9);
}
