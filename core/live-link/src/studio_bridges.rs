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

/// Exports a watertight triangle mesh as a standard little-endian binary `.stl` buffer (`84 + 50 * tris` bytes).
pub fn export_binary_stl_bytes(
    header: &str,
    positions: &[[f32; 3]],
    indices: &[[u32; 3]],
) -> Result<Vec<u8>, String> {
    if indices.is_empty() {
        return Err("STL export requires at least one triangle".to_string());
    }
    if positions.is_empty() {
        return Err("STL export requires non-empty vertex positions".to_string());
    }
    for (vi, p) in positions.iter().enumerate() {
        if !p.iter().all(|v| v.is_finite()) {
            return Err(format!("STL vertex {vi} has non-finite coordinate"));
        }
    }

    let tri_count = u32::try_from(indices.len())
        .map_err(|_| "STL triangle count exceeds u32".to_string())?;
    let mut buf = Vec::with_capacity(84 + indices.len() * 50);

    let mut hdr = [b' '; 80];
    let prefix = format!("Broadsword CAD STL: {}", header.trim());
    let copy_n = prefix.len().min(80);
    hdr[..copy_n].copy_from_slice(&prefix.as_bytes()[..copy_n]);
    buf.extend_from_slice(&hdr);
    buf.extend_from_slice(&tri_count.to_le_bytes());

    let n_verts = positions.len();
    for (ti, &[ia, ib, ic]) in indices.iter().enumerate() {
        let (a, b, c) = (ia as usize, ib as usize, ic as usize);
        if a >= n_verts || b >= n_verts || c >= n_verts {
            return Err(format!("STL triangle {ti} has out-of-bounds index"));
        }
        let p0 = positions[a];
        let p1 = positions[b];
        let p2 = positions[c];
        let u = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
        let v = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
        let nx = u[1] * v[2] - u[2] * v[1];
        let ny = u[2] * v[0] - u[0] * v[2];
        let nz = u[0] * v[1] - u[1] * v[0];
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        let n = if len > 1e-12 {
            [nx / len, ny / len, nz / len]
        } else {
            [0.0, 0.0, 1.0]
        };

        for coord in n.into_iter().chain(p0).chain(p1).chain(p2) {
            buf.extend_from_slice(&coord.to_le_bytes());
        }
        buf.extend_from_slice(&0u16.to_le_bytes());
    }
    Ok(buf)
}

/// Exports a print-ready topographic contour map SVG (`800x600`) with hypsometric fill,
/// 8 marching-squares iso-contour levels, north arrow, scale bar, and legend.
pub fn export_dem_contour_svg(
    title: &str,
    ncols: usize,
    nrows: usize,
    heights: &[f32],
    biome_label: &str,
) -> Result<String, String> {
    if title.trim().is_empty() {
        return Err("SVG map title must not be empty".to_string());
    }
    if ncols < 2 || nrows < 2 {
        return Err(format!("DEM contour grid {ncols}x{nrows} must be at least 2x2"));
    }
    let expected = ncols
        .checked_mul(nrows)
        .ok_or_else(|| "DEM grid dimensions overflow".to_string())?;
    if heights.len() != expected {
        return Err(format!(
            "DEM heights len {} != expected {}",
            heights.len(),
            expected
        ));
    }
    let mut min_h = f32::INFINITY;
    let mut max_h = f32::NEG_INFINITY;
    for (i, &h) in heights.iter().enumerate() {
        if !h.is_finite() {
            return Err(format!("DEM cell {i} height is non-finite"));
        }
        min_h = min_h.min(h);
        max_h = max_h.max(h);
    }
    let span = (max_h - min_h).max(1e-4);

    let (mx, my, mw, mh) = (40.0_f32, 68.0_f32, 590.0_f32, 470.0_f32);
    let cell_w = mw / (ncols - 1) as f32;
    let cell_h = mh / (nrows - 1) as f32;

    let mut out = String::with_capacity(heights.len() * 48 + 2048);
    out.push_str("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"800\" height=\"600\" viewBox=\"0 0 800 600\">\n");
    out.push_str("<rect width=\"800\" height=\"600\" fill=\"#0f141e\"/>\n");
    out.push_str("<rect x=\"16\" y=\"16\" width=\"768\" height=\"568\" rx=\"8\" fill=\"#151c2a\" stroke=\"#3a4b68\" stroke-width=\"2\"/>\n");
    let _ = writeln!(
        out,
        "<text x=\"40\" y=\"46\" fill=\"#e8f1ff\" font-family=\"monospace\" font-size=\"18\" font-weight=\"bold\">BROADSWORD TOPO SHEET: {} [{}]</text>",
        title.trim(),
        biome_label.trim()
    );

    // Hypsometric cell background
    for r in 0..(nrows - 1) {
        for c in 0..(ncols - 1) {
            let h_avg = 0.25
                * (heights[r * ncols + c]
                    + heights[r * ncols + c + 1]
                    + heights[(r + 1) * ncols + c]
                    + heights[(r + 1) * ncols + c + 1]);
            let t = ((h_avg - min_h) / span).clamp(0.0, 1.0);
            let cr = (28.0 + t * 145.0).round() as u8;
            let cg = (62.0 + t * 130.0).round() as u8;
            let cb = (56.0 + t * 90.0).round() as u8;
            let x = mx + c as f32 * cell_w;
            let y = my + r as f32 * cell_h;
            let _ = writeln!(
                out,
                "<rect x=\"{x:.1}\" y=\"{y:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"rgb({cr},{cg},{cb})\"/>",
                cell_w + 0.6,
                cell_h + 0.6
            );
        }
    }

    // Marching-squares iso-contour levels
    const CONTOUR_LEVELS: usize = 8;
    for lvl in 1..CONTOUR_LEVELS {
        let iso = min_h + span * (lvl as f32 / CONTOUR_LEVELS as f32);
        let major = lvl % 2 == 0;
        let stroke = if major { "#f4e8b8" } else { "#22303c" };
        let sw = if major { "1.4" } else { "0.8" };

        for r in 0..(nrows - 1) {
            for c in 0..(ncols - 1) {
                let h0 = heights[r * ncols + c];
                let h1 = heights[r * ncols + c + 1];
                let h2 = heights[(r + 1) * ncols + c + 1];
                let h3 = heights[(r + 1) * ncols + c];
                let x0 = mx + c as f32 * cell_w;
                let y0 = my + r as f32 * cell_h;

                let mut pts = Vec::with_capacity(4);
                let edges = [
                    (h0, h1, (x0, y0), (x0 + cell_w, y0)),
                    (h1, h2, (x0 + cell_w, y0), (x0 + cell_w, y0 + cell_h)),
                    (h2, h3, (x0 + cell_w, y0 + cell_h), (x0, y0 + cell_h)),
                    (h3, h0, (x0, y0 + cell_h), (x0, y0)),
                ];
                for (va, vb, pa, pb) in edges {
                    if (va < iso && vb >= iso) || (vb < iso && va >= iso) {
                        let denom = (vb - va).abs().max(1e-6);
                        let frac = ((iso - va).abs() / denom).clamp(0.0, 1.0);
                        pts.push((pa.0 + (pb.0 - pa.0) * frac, pa.1 + (pb.1 - pa.1) * frac));
                    }
                }
                if pts.len() >= 2 {
                    let _ = writeln!(
                        out,
                        "<line x1=\"{:.1}\" y1=\"{:.1}\" x2=\"{:.1}\" y2=\"{:.1}\" stroke=\"{stroke}\" stroke-width=\"{sw}\"/>",
                        pts[0].0, pts[0].1, pts[1].0, pts[1].1
                    );
                }
            }
        }
    }

    let _ = writeln!(
        out,
        "<rect x=\"{mx:.1}\" y=\"{my:.1}\" width=\"{mw:.1}\" height=\"{mh:.1}\" fill=\"none\" stroke=\"#94b2d8\" stroke-width=\"1.5\"/>"
    );
    // North arrow & metadata sidebar
    out.push_str("<polygon points=\"705,95 693,132 705,122 717,132\" fill=\"#8ce8ff\"/>\n");
    out.push_str("<text x=\"700\" y=\"88\" fill=\"#e8f1ff\" font-family=\"monospace\" font-size=\"14\">N</text>\n");
    let _ = writeln!(
        out,
        "<text x=\"650\" y=\"175\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"12\">GRID: {ncols}x{nrows}</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"650\" y=\"196\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"12\">MIN: {min_h:.1} m</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"650\" y=\"217\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"12\">MAX: {max_h:.1} m</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"650\" y=\"238\" fill=\"#c8daf2\" font-family=\"monospace\" font-size=\"12\">CONTOURS: 7</text>"
    );
    out.push_str("<line x1=\"40\" y1=\"560\" x2=\"160\" y2=\"560\" stroke=\"#e8f1ff\" stroke-width=\"3\"/>\n");
    out.push_str("<text x=\"170\" y=\"564\" fill=\"#b8cce8\" font-family=\"monospace\" font-size=\"12\">SCALE 0 — 20 m (PRINT 300 DPI VECTOR)</text>\n");
    out.push_str("</svg>\n");
    Ok(out)
}

fn png_crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg() & 0xEDB8_8320_u32;
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    let len = data.len() as u32;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&png_crc32(chunk_type, data).to_be_bytes());
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut a = 1_u32;
    let mut b = 0_u32;
    for &byte in data {
        a = (a + u32::from(byte)) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

/// Encodes an RGBA8 image into a valid standalone PNG byte stream using pure `std`
/// (uncompressed stored-DEFLATE zlib blocks + IEEE CRC-32 + Adler-32).
pub fn export_rgba_png_bytes(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("PNG dimensions must be non-zero".to_string());
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "PNG pixel dimensions overflow".to_string())?;
    if rgba.len() != expected {
        return Err(format!(
            "PNG RGBA slice len {} != expected {}",
            rgba.len(),
            expected
        ));
    }

    let stride = width as usize * 4;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for row in 0..height as usize {
        raw.push(0); // Filter type 0 (None)
        let start = row * stride;
        raw.extend_from_slice(&rgba[start..start + stride]);
    }

    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78); // CMF: 32K window, Deflate
    zlib.push(0x01); // FLG: fastest, valid FCHECK ((0x78*256 + 0x01) % 31 == 0)

    let mut pos = 0usize;
    if raw.is_empty() {
        zlib.extend_from_slice(&[0x01, 0x00, 0x00, 0xFF, 0xFF]);
    } else {
        while pos < raw.len() {
            let chunk_len = (raw.len() - pos).min(65_535);
            let is_final = u8::from(pos + chunk_len == raw.len());
            let len_u16 = chunk_len as u16;
            let nlen_u16 = !len_u16;
            zlib.push(is_final);
            zlib.extend_from_slice(&len_u16.to_le_bytes());
            zlib.extend_from_slice(&nlen_u16.to_le_bytes());
            zlib.extend_from_slice(&raw[pos..pos + chunk_len]);
            pos += chunk_len;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0_u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

/// Exports a colored triangle mesh into a self-contained binary glTF 2.0 (`.glb`) container.
pub fn export_glb_bytes(
    mesh_name: &str,
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
    colors: &[[f32; 3]],
    indices: &[[u32; 3]],
) -> Result<Vec<u8>, String> {
    let clean_name: String = mesh_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if clean_name.is_empty() {
        return Err("GLB mesh name must not be empty".to_string());
    }
    if positions.is_empty() || indices.is_empty() {
        return Err("GLB export requires non-empty vertices and triangles".to_string());
    }
    if normals.len() != positions.len() || colors.len() != positions.len() {
        return Err("GLB normals and colors length must match positions".to_string());
    }

    let mut min_p = [f32::INFINITY; 3];
    let mut max_p = [f32::NEG_INFINITY; 3];
    for (vi, p) in positions.iter().enumerate() {
        if !p.iter().all(|v| v.is_finite())
            || !normals[vi].iter().all(|v| v.is_finite())
            || !colors[vi].iter().all(|v| v.is_finite())
        {
            return Err(format!("GLB vertex {vi} contains non-finite attribute"));
        }
        for k in 0..3 {
            min_p[k] = min_p[k].min(p[k]);
            max_p[k] = max_p[k].max(p[k]);
        }
    }

    let n_verts = positions.len();
    for (ti, &[a, b, c]) in indices.iter().enumerate() {
        if a as usize >= n_verts || b as usize >= n_verts || c as usize >= n_verts {
            return Err(format!("GLB triangle {ti} index out of bounds"));
        }
    }

    let pos_bytes = positions.len() * 12;
    let norm_bytes = normals.len() * 12;
    let col_bytes = colors.len() * 12;
    let idx_bytes = indices.len() * 12;
    let norm_off = pos_bytes;
    let col_off = norm_off + norm_bytes;
    let idx_off = col_off + col_bytes;
    let raw_bin_len = idx_off + idx_bytes;
    let bin_padded_len = (raw_bin_len + 3) & !3;

    let mut bin = Vec::with_capacity(bin_padded_len);
    for p in positions {
        for v in p {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    for n in normals {
        for v in n {
            bin.extend_from_slice(&v.to_le_bytes());
        }
    }
    for c in colors {
        for v in c {
            bin.extend_from_slice(&v.clamp(0.0, 1.0).to_le_bytes());
        }
    }
    for &[a, b, c] in indices {
        bin.extend_from_slice(&a.to_le_bytes());
        bin.extend_from_slice(&b.to_le_bytes());
        bin.extend_from_slice(&c.to_le_bytes());
    }
    while bin.len() < bin_padded_len {
        bin.push(0);
    }

    let idx_count = indices.len() * 3;
    let mut json = format!(
        concat!(
            "{{\"asset\":{{\"version\":\"2.0\",\"generator\":\"Broadsword Studio\"}},",
            "\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],",
            "\"nodes\":[{{\"mesh\":0,\"name\":\"{}\"}}],",
            "\"meshes\":[{{\"name\":\"{}\",\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1,\"COLOR_0\":2}},\"indices\":3,\"material\":0}}]}}],",
            "\"materials\":[{{\"name\":\"hero_mat\",\"pbrMetallicRoughness\":{{\"baseColorFactor\":[1.0,1.0,1.0,1.0],\"metallicFactor\":0.2,\"roughnessFactor\":0.55}}}}],",
            "\"buffers\":[{{\"byteLength\":{}}}],",
            "\"bufferViews\":[",
            "{{\"buffer\":0,\"byteOffset\":0,\"byteLength\":{},\"target\":34962}},",
            "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{},\"target\":34962}},",
            "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{},\"target\":34962}},",
            "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{},\"target\":34963}}",
            "],",
            "\"accessors\":[",
            "{{\"bufferView\":0,\"componentType\":5126,\"count\":{},\"type\":\"VEC3\",\"min\":[{:.6},{:.6},{:.6}],\"max\":[{:.6},{:.6},{:.6}]}},",
            "{{\"bufferView\":1,\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}},",
            "{{\"bufferView\":2,\"componentType\":5126,\"count\":{},\"type\":\"VEC3\"}},",
            "{{\"bufferView\":3,\"componentType\":5125,\"count\":{},\"type\":\"SCALAR\"}}",
            "]}}"
        ),
        clean_name,
        clean_name,
        raw_bin_len,
        pos_bytes,
        norm_off,
        norm_bytes,
        col_off,
        col_bytes,
        idx_off,
        idx_bytes,
        n_verts,
        min_p[0],
        min_p[1],
        min_p[2],
        max_p[0],
        max_p[1],
        max_p[2],
        n_verts,
        n_verts,
        idx_count
    )
    .into_bytes();
    while json.len() % 4 != 0 {
        json.push(b' ');
    }

    let total_len = (12 + 8 + json.len() + 8 + bin.len()) as u32;
    let mut glb = Vec::with_capacity(total_len as usize);
    glb.extend_from_slice(b"glTF");
    glb.extend_from_slice(&2u32.to_le_bytes());
    glb.extend_from_slice(&total_len.to_le_bytes());

    glb.extend_from_slice(&(json.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x4E4F_534A_u32.to_le_bytes()); // "JSON"
    glb.extend_from_slice(&json);

    glb.extend_from_slice(&(bin.len() as u32).to_le_bytes());
    glb.extend_from_slice(&0x004E_4942_u32.to_le_bytes()); // "BIN\0"
    glb.extend_from_slice(&bin);
    Ok(glb)
}
