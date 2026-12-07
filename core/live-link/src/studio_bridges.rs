//! Pure-std interchange bridges for Studio modes (`CAD` STEP AP214, `Geo` DEM `.asc`, `Audio` PCM16 WAV).

use std::fmt::Write as _;

/// Exports a parametric box/bracket solid with fillet metadata as ISO-10303-21 STEP AP214 ASCII text.
pub fn export_parametric_step_ap214(
    part_name: &str,
    dims_m: [f32; 3],
    fillet_r_m: f32,
) -> Result<String, String> {
    let trimmed = part_name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("part_name must be 1..=128 characters".into());
    }
    if trimmed.contains(['\n', '\r', '\0']) {
        return Err("part_name contains forbidden control characters".into());
    }
    for (axis, &d) in dims_m.iter().enumerate() {
        if !d.is_finite() || d <= 0.0 {
            return Err(format!("dimension axis {axis} must be finite and > 0"));
        }
    }
    if !fillet_r_m.is_finite() || fillet_r_m < 0.0 {
        return Err("fillet_r_m must be finite and >= 0".into());
    }
    let min_dim = dims_m[0].min(dims_m[1]).min(dims_m[2]);
    if fillet_r_m * 2.0 >= min_dim {
        return Err(format!(
            "fillet_r_m ({fillet_r_m}) too large for minimum dimension ({min_dim})"
        ));
    }

    let safe_name = trimmed.replace('\'', "''");
    let [hx, hy, hz] = [dims_m[0] * 0.5, dims_m[1] * 0.5, dims_m[2] * 0.5];
    let corners = [
        [-hx, -hy, -hz],
        [hx, -hy, -hz],
        [hx, hy, -hz],
        [-hx, hy, -hz],
        [-hx, -hy, hz],
        [hx, -hy, hz],
        [hx, hy, hz],
        [-hx, hy, hz],
    ];
    let faces: [[usize; 4]; 6] = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [2, 3, 7, 6],
        [0, 4, 7, 3],
        [1, 2, 6, 5],
    ];
    let normals: [[f32; 3]; 6] = [
        [0.0, 0.0, -1.0],
        [0.0, 0.0, 1.0],
        [0.0, -1.0, 0.0],
        [0.0, 1.0, 0.0],
        [-1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
    ];
    let ref_dirs: [[f32; 3]; 6] = [
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 1.0, 0.0],
    ];

    let mut out = String::with_capacity(4096);
    out.push_str("ISO-10303-21;\n");
    out.push_str("HEADER;\n");
    out.push_str("FILE_DESCRIPTION(('Broadsword Parametric CAD Solid'),'2;1');\n");
    let _ = writeln!(
        out,
        "FILE_NAME('{safe_name}.stp','2026-01-01T00:00:00',('Broadsword Studio'),('Broadsword'),'Broadsword-STEP-AP214','Broadsword','');"
    );
    out.push_str("FILE_SCHEMA(('AUTOMOTIVE_DESIGN { 1 0 10303 214 1 1 1 1 }'));\n");
    out.push_str("ENDSEC;\n");
    out.push_str("DATA;\n");
    let _ = writeln!(
        out,
        "/* PARAMETRIC_DIMS_M=({:.6},{:.6},{:.6}) FILLET_R_M={:.6} */",
        dims_m[0], dims_m[1], dims_m[2], fillet_r_m
    );
    out.push_str("#1=APPLICATION_CONTEXT('automotive design');\n");
    out.push_str("#2=APPLICATION_PROTOCOL_DEFINITION('international standard','automotive_design',2000,#1);\n");
    let _ = writeln!(out, "#3=PRODUCT('{safe_name}','{safe_name}','',(#4));");
    out.push_str("#4=PRODUCT_CONTEXT('',#1,'mechanical');\n");
    out.push_str("#5=PRODUCT_DEFINITION_FORMATION('','',#3);\n");
    out.push_str("#6=PRODUCT_DEFINITION_CONTEXT('part definition',#1,'design');\n");
    out.push_str("#7=PRODUCT_DEFINITION('design','',#5,#6);\n");
    out.push_str("#8=PRODUCT_DEFINITION_SHAPE('','',#7);\n");
    out.push_str("#9=(LENGTH_UNIT()NAMED_UNIT(*)SI_UNIT($,.METRE.));\n");
    out.push_str("#10=(NAMED_UNIT(*)PLANE_ANGLE_UNIT()SI_UNIT($,.RADIAN.));\n");
    out.push_str("#11=(NAMED_UNIT(*)SOLID_ANGLE_UNIT()SI_UNIT($,.STERADIAN.));\n");
    out.push_str("#12=UNCERTAINTY_MEASURE_WITH_UNIT(LENGTH_MEASURE(1.0E-06),#9,'distance_accuracy_value','confusion accuracy');\n");
    out.push_str("#13=(GEOMETRIC_REPRESENTATION_CONTEXT(3)GLOBAL_UNCERTAINTY_ASSIGNED_CONTEXT((#12))GLOBAL_UNIT_ASSIGNED_CONTEXT((#9,#10,#11))REPRESENTATION_CONTEXT('Context3D','3D'));\n");
    out.push_str("#14=CARTESIAN_POINT('',(0.0,0.0,0.0));\n");
    out.push_str("#15=DIRECTION('',(0.0,0.0,1.0));\n");
    out.push_str("#16=DIRECTION('',(1.0,0.0,0.0));\n");
    out.push_str("#17=AXIS2_PLACEMENT_3D('',#14,#15,#16);\n");
    let _ = writeln!(out, "#18=MANIFOLD_SOLID_BREP('{safe_name}',#19);");
    out.push_str("#19=CLOSED_SHELL('',(#20,#21,#22,#23,#24,#25));\n");
    let _ = writeln!(
        out,
        "#26=ADVANCED_BREP_SHAPE_REPRESENTATION('{safe_name}',(#18,#17),#13);"
    );
    out.push_str("#27=SHAPE_DEFINITION_REPRESENTATION(#8,#26);\n");

    let mut next_id = 30usize;
    let mut corner_pt_ids = [0usize; 8];
    let mut vertex_ids = [0usize; 8];
    for (i, c) in corners.iter().enumerate() {
        let pt_id = next_id;
        let v_id = next_id + 1;
        next_id += 2;
        corner_pt_ids[i] = pt_id;
        vertex_ids[i] = v_id;
        let _ = writeln!(
            out,
            "#{pt_id}=CARTESIAN_POINT('',({:.6},{:.6},{:.6}));",
            c[0], c[1], c[2]
        );
        let _ = writeln!(out, "#{v_id}=VERTEX_POINT('',#{pt_id});");
    }

    for (f_idx, quad) in faces.iter().enumerate() {
        let face_id = 20 + f_idx;
        let c0 = corners[quad[0]];
        let n = normals[f_idx];
        let r = ref_dirs[f_idx];
        let origin_id = next_id;
        let norm_id = next_id + 1;
        let ref_id = next_id + 2;
        let axis_id = next_id + 3;
        let plane_id = next_id + 4;
        next_id += 5;
        let _ = writeln!(
            out,
            "#{origin_id}=CARTESIAN_POINT('',({:.6},{:.6},{:.6}));",
            c0[0], c0[1], c0[2]
        );
        let _ = writeln!(
            out,
            "#{norm_id}=DIRECTION('',({:.6},{:.6},{:.6}));",
            n[0], n[1], n[2]
        );
        let _ = writeln!(
            out,
            "#{ref_id}=DIRECTION('',({:.6},{:.6},{:.6}));",
            r[0], r[1], r[2]
        );
        let _ = writeln!(
            out,
            "#{axis_id}=AXIS2_PLACEMENT_3D('',#{origin_id},#{norm_id},#{ref_id});"
        );
        let _ = writeln!(out, "#{plane_id}=PLANE('',#{axis_id});");

        let mut oriented_edge_ids = [0usize; 4];
        for e in 0..4 {
            let a = quad[e];
            let b = quad[(e + 1) % 4];
            let dir = [
                corners[b][0] - corners[a][0],
                corners[b][1] - corners[a][1],
                corners[b][2] - corners[a][2],
            ];
            let len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt().max(1e-6);
            let dir_id = next_id;
            let vec_id = next_id + 1;
            let line_id = next_id + 2;
            let ec_id = next_id + 3;
            let oe_id = next_id + 4;
            next_id += 5;
            let _ = writeln!(
                out,
                "#{dir_id}=DIRECTION('',({:.6},{:.6},{:.6}));",
                dir[0] / len,
                dir[1] / len,
                dir[2] / len
            );
            let _ = writeln!(out, "#{vec_id}=VECTOR('',#{dir_id},{len:.6});");
            let _ = writeln!(
                out,
                "#{line_id}=LINE('',#{},#{vec_id});",
                corner_pt_ids[a]
            );
            let _ = writeln!(
                out,
                "#{ec_id}=EDGE_CURVE('',#{},#{},#{line_id},.T.);",
                vertex_ids[a], vertex_ids[b]
            );
            let _ = writeln!(out, "#{oe_id}=ORIENTED_EDGE('',*,*,#{ec_id},.T.);");
            oriented_edge_ids[e] = oe_id;
        }
        let loop_id = next_id;
        let bound_id = next_id + 1;
        next_id += 2;
        let _ = writeln!(
            out,
            "#{loop_id}=EDGE_LOOP('',(#{},#{},#{},#{}));",
            oriented_edge_ids[0],
            oriented_edge_ids[1],
            oriented_edge_ids[2],
            oriented_edge_ids[3]
        );
        let _ = writeln!(out, "#{bound_id}=FACE_OUTER_BOUND('',#{loop_id},.T.);");
        let _ = writeln!(
            out,
            "#{face_id}=ADVANCED_FACE('',(#{bound_id}),#{plane_id},.T.);"
        );
    }

    out.push_str("ENDSEC;\n");
    out.push_str("END-ISO-10303-21;\n");
    Ok(out)
}

/// Generates a deterministic synthetic ESRI ASCII Grid (`.asc`) DEM for supported presets:
/// `"alpine_ridge"`, `"volcanic_caldera"`, or `"river_canyon"`.
pub fn generate_synthetic_dem_ascii(
    preset: &str,
    size: usize,
    seed: u64,
) -> Result<String, String> {
    if !(2..=1024).contains(&size) {
        return Err(format!("DEM grid size {size} must be within 2..=1024"));
    }
    let preset_norm = preset.trim().to_ascii_lowercase();
    if !matches!(
        preset_norm.as_str(),
        "alpine_ridge" | "volcanic_caldera" | "river_canyon"
    ) {
        return Err(format!("unknown synthetic DEM preset '{preset}'"));
    }

    let phase_a = ((seed.wrapping_mul(6364136223846793005).wrapping_add(1)) % 1000) as f64 * 0.00628;
    let phase_b = (((seed >> 12).wrapping_mul(1442695040888963407).wrapping_add(7)) % 1000) as f64 * 0.00628;

    let mut out = String::with_capacity(size * size * 8 + 128);
    let _ = writeln!(out, "ncols {size}");
    let _ = writeln!(out, "nrows {size}");
    out.push_str("xllcorner 0.0\n");
    out.push_str("yllcorner 0.0\n");
    out.push_str("cellsize 10.0\n");
    out.push_str("NODATA_value -9999\n");

    let denom = (size - 1) as f64;
    for r in 0..size {
        let ny = (r as f64 / denom) * 2.0 - 1.0;
        for c in 0..size {
            let nx = (c as f64 / denom) * 2.0 - 1.0;
            let elev = match preset_norm.as_str() {
                "alpine_ridge" => {
                    let ridge = (1.0 - (ny - 0.22 * (nx * 3.1 + phase_a).sin()).abs()).max(0.0);
                    let detail = 0.25 * (nx * 5.0 + phase_a).sin() * (ny * 4.5 + phase_b).cos()
                        + 0.12 * ((nx + ny) * 9.0 + phase_b).sin();
                    400.0 + 950.0 * ridge.powf(1.35) + 180.0 * detail
                }
                "volcanic_caldera" => {
                    let dist = (nx * nx + ny * ny).sqrt();
                    let cone = (1.0 - dist * 0.88).max(0.0) * 1200.0;
                    let crater = (-((dist - 0.05) / 0.24).powi(2)).exp() * 520.0;
                    let rim = (-((dist - 0.30) / 0.11).powi(2)).exp() * 260.0;
                    let flutes = 65.0 * (nx.atan2(ny) * 7.0 + phase_a).sin() * dist.min(1.0);
                    320.0 + cone + rim - crater + flutes
                }
                "river_canyon" => {
                    let meander = 0.26 * (ny * 2.8 + phase_a).sin() + 0.09 * (ny * 6.0 + phase_b).cos();
                    let dist_river = (nx - meander).abs();
                    let canyon_cut = (-((dist_river) / 0.20).powi(2)).exp() * 580.0;
                    let terrace = 110.0 * (dist_river * 10.0).sin().abs();
                    let plateau = 780.0 + 70.0 * (nx * 3.0 + phase_b).cos() * (ny * 3.0).sin();
                    (plateau + terrace - canyon_cut).max(40.0)
                }
                _ => unreachable!(),
            };
            if c > 0 {
                out.push(' ');
            }
            let _ = write!(out, "{elev:.2}");
        }
        out.push('\n');
    }

    Ok(out)
}

/// Encodes mono 16-bit signed PCM samples into a standard 44-byte header RIFF/WAVE payload.
pub fn encode_pcm16_wav_bytes(sample_rate: u32, mono_samples: &[i16]) -> Vec<u8> {
    let data_bytes = (mono_samples.len().saturating_mul(2)) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sample_rate.saturating_mul(2);
    let block_align: u16 = 2;
    let bits_per_sample: u16 = 16;

    let mut buf = Vec::with_capacity(44 + mono_samples.len() * 2);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&riff_size.to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format = 1
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&bits_per_sample.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in mono_samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    buf
}

#[derive(Clone, Copy, Debug)]
pub struct EdlClipSpec<'a> {
    pub name: &'a str,
    pub track: &'a str,
    pub start_sec: f32,
    pub duration_sec: f32,
    pub gain_db: f32,
}

fn format_smpte_30fps(sec: f32) -> String {
    let total_frames = (sec.max(0.0) * 30.0).round() as u32;
    let frames = total_frames % 30;
    let total_secs = total_frames / 30;
    let s = total_secs % 60;
    let total_mins = total_secs / 60;
    let m = total_mins % 60;
    let h = total_mins / 60;
    format!("{h:02}:{m:02}:{s:02}:{frames:02}")
}

/// Exports a CMX3600-style Edit Decision List (`.edl`) from NLE timeline clips.
pub fn export_edl_text(title: &str, clips: &[EdlClipSpec<'_>]) -> Result<String, String> {
    let clean_title: String = title
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == ' ')
        .collect();
    if clean_title.trim().is_empty() {
        return Err("EDL title must not be empty".to_string());
    }
    if clips.is_empty() {
        return Err("EDL export requires at least one clip".to_string());
    }

    let mut out = String::new();
    let _ = writeln!(out, "TITLE: {}", clean_title.trim());
    out.push_str("FCM: NON-DROP FRAME\n\n");

    for (idx, clip) in clips.iter().enumerate() {
        if clip.name.trim().is_empty() {
            return Err(format!("clip {idx} name must not be empty"));
        }
        if !clip.start_sec.is_finite()
            || clip.start_sec < 0.0
            || !clip.duration_sec.is_finite()
            || clip.duration_sec <= 0.0
            || !clip.gain_db.is_finite()
        {
            return Err(format!("clip '{}' has invalid timing or gain", clip.name));
        }
        let rec_in = format_smpte_30fps(clip.start_sec);
        let rec_out = format_smpte_30fps(clip.start_sec + clip.duration_sec);
        let src_in = format_smpte_30fps(0.0);
        let src_out = format_smpte_30fps(clip.duration_sec);
        let track = if clip.track.eq_ignore_ascii_case("A") || clip.track.eq_ignore_ascii_case("AUDIO") {
            "A"
        } else {
            "V"
        };
        let _ = writeln!(
            out,
            "{:03}  REEL{:03}  {:<5} C        {} {} {} {}",
            idx + 1,
            idx + 1,
            track,
            src_in,
            src_out,
            rec_in,
            rec_out
        );
        let _ = writeln!(out, "* FROM CLIP NAME: {}", clip.name.trim());
        let _ = writeln!(out, "* GAIN DB: {:.2}\n", clip.gain_db);
    }

    Ok(out)
}

fn gerber_coord_34(mm: f32) -> i64 {
    (f64::from(mm) * 10_000.0).round() as i64
}

/// Exports a 2-layer PCB Gerber file (`RS-274X`, millimeter units, `FSLAX34Y34`).
pub fn export_pcb_gerber_rs274x(
    board_name: &str,
    width: usize,
    height: usize,
    grid_mm: f32,
    pads: &[(usize, usize)],
    traces: &[(usize, usize, u8)],
    layer: u8,
) -> Result<String, String> {
    if board_name.trim().is_empty() {
        return Err("PCB board name must not be empty".to_string());
    }
    if width == 0 || height == 0 || !grid_mm.is_finite() || grid_mm <= 0.0 {
        return Err("PCB dimensions and grid pitch must be positive finite values".to_string());
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "G04 Broadsword EDA RS-274X Layer {} ({})*",
        layer,
        board_name.trim()
    );
    out.push_str("%FSLAX34Y34*%\n");
    out.push_str("%MOMM*%\n");
    out.push_str("%ADD10C,0.8000*%\n");
    out.push_str("%ADD11C,0.3500*%\n");

    // Board outline rectangle
    let bw = gerber_coord_34(width as f32 * grid_mm);
    let bh = gerber_coord_34(height as f32 * grid_mm);
    out.push_str("D11*\n");
    let _ = writeln!(out, "X0Y0D02*");
    let _ = writeln!(out, "X{bw}Y0D01*");
    let _ = writeln!(out, "X{bw}Y{bh}D01*");
    let _ = writeln!(out, "X0Y{bh}D01*");
    let _ = writeln!(out, "X0Y0D01*");

    // Through-hole pads appear on copper layers
    out.push_str("D10*\n");
    for &(px, py) in pads {
        if px < width && py < height {
            let cx = gerber_coord_34((px as f32 + 0.5) * grid_mm);
            let cy = gerber_coord_34((py as f32 + 0.5) * grid_mm);
            let _ = writeln!(out, "X{cx}Y{cy}D03*");
        }
    }

    // Copper traces filtered to the requested layer
    out.push_str("D11*\n");
    let layer_cells: Vec<(usize, usize)> = traces
        .iter()
        .filter(|&&(x, y, l)| l == layer && x < width && y < height)
        .map(|&(x, y, _)| (x, y))
        .collect();
    for &(tx, ty) in &layer_cells {
        let cx = gerber_coord_34((tx as f32 + 0.5) * grid_mm);
        let cy = gerber_coord_34((ty as f32 + 0.5) * grid_mm);
        let _ = writeln!(out, "X{cx}Y{cy}D03*");
        // Connect right and down neighbors with linear draw strokes
        if layer_cells.contains(&(tx + 1, ty)) {
            let nx = gerber_coord_34((tx as f32 + 1.5) * grid_mm);
            let _ = writeln!(out, "X{cx}Y{cy}D02*");
            let _ = writeln!(out, "X{nx}Y{cy}D01*");
        }
        if layer_cells.contains(&(tx, ty + 1)) {
            let ny = gerber_coord_34((ty as f32 + 1.5) * grid_mm);
            let _ = writeln!(out, "X{cx}Y{cy}D02*");
            let _ = writeln!(out, "X{cx}Y{ny}D01*");
        }
    }

    out.push_str("M02*\n");
    Ok(out)
}

/// Exports an Excellon NC drill file (`.drl`, metric) for PCB pads.
pub fn export_pcb_excellon_drl(pads: &[(usize, usize)], grid_mm: f32) -> Result<String, String> {
    if !grid_mm.is_finite() || grid_mm <= 0.0 {
        return Err("PCB drill grid pitch must be positive finite".to_string());
    }
    let mut out = String::new();
    out.push_str("M48\n");
    out.push_str("METRIC,TZ\n");
    out.push_str("T1C0.400\n");
    out.push_str("%\n");
    out.push_str("T1\n");
    for &(px, py) in pads {
        let cx = (px as f32 + 0.5) * grid_mm;
        let cy = (py as f32 + 0.5) * grid_mm;
        let _ = writeln!(out, "X{cx:.3}Y{cy:.3}");
    }
    out.push_str("M30\n");
    Ok(out)
}
