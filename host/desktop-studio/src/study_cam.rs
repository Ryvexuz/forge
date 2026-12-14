//! Revision-bound rectangular study simulations. This deliberately exposes no
//! machine interface. Stock XY uses the lower left as datum, with Z=0 at top.
//! The drawn blank includes the outer waste, which remains in the backplot.
use crate::engineering_project::EngineeringProject;
use crate::viewport::{ClipRect, StudioFramebuffer, VIEWPORT_RECT, rgb};
use asset_db::sha256_hex;
use cam::{
    BackplotConfig, BackplotReport, ContourSide, CuttingParams, Operation, Polygon2D, StockSpec,
    ToolMove, ToolSpec, export_gcode_rs274, generate_toolpath, parse_gcode_rs274,
    simulate_and_verify_gcode,
};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

const DISCLAIMER: &str = "SIMULATION ONLY - NOT FOR MACHINERY";
const R: f64 = 3.;
fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(crate) struct Preview {
    title: String,
    digest: String,
    dims: [f64; 3],
    offset: [f64; 2],
    nc: String,
    // One full-depth circuit, read back from the serialized program.
    path: Vec<[f64; 2]>,
    report: BackplotReport,
}

impl Preview {
    pub(crate) fn build(p: &EngineeringProject, offset: [f64; 2]) -> Result<Self, String> {
        let solid = p.part().final_solid().ok_or("Missing study solid")?;
        // H04 verifies all eight corners and the volume on create, edit and open.
        // Reject anything outside the bounded millimetre preview domain here.
        let dims = p.spec().dims_mm;
        let [w, h, z] = dims;
        let [x, y] = offset;
        for (v, min, max) in [
            (w, 50., 2000.),
            (h, 20., 300.),
            (z, 5., 220.),
            (x, 8., 16.),
            (y, 8., 16.),
        ] {
            if !(min..=max).contains(&v) || (v * 1000. - (v * 1000.).round()).abs() > 1e-7 {
                return Err(format!(
                    "CAM expected {min}..{max} mm on the 0.001 mm grid, got {v}"
                ));
            }
        }
        let mut face = Vec::new();
        let tol = p.part().brep_config().length_tol_mm;
        for v in solid.vertices() {
            if (v.point[2] - z).abs() <= tol {
                face.push([v.point[0] + x, v.point[1] + y]);
            }
        }
        face.sort_by(|a, b| {
            let angle = |v: &[f64; 2]| (v[1] - y - h / 2.).atan2(v[0] - x - w / 2.);
            angle(a).total_cmp(&angle(b))
        });
        if face.len() != 4 {
            return Err("CAM requires a rectangular top face".into());
        }
        let profile = Polygon2D::new(face).map_err(error)?;
        let stock = StockSpec::new(0., w + 24., 0., h + 24., 0., -z).map_err(error)?;
        // Fixed virtual tool and motion settings for comparing digital contours.
        let tool = ToolSpec::new(1, 2. * R, 220.).map_err(error)?;
        let settings = CuttingParams {
            stepover_mm: 2.,
            stepdown_mm: 10.,
            safe_z_mm: 5.,
            feed_xy_mm_min: 600.,
            feed_z_mm_min: 200.,
            spindle_rpm: 12000,
            lead_in_radius_mm: 0.,
        };
        let ops = [Operation::Contour2D {
            profile,
            side: ContourSide::Outer,
            z_top: 0.,
            z_bottom: -z,
        }];
        let plan = generate_toolpath(&stock, &tool, &settings, &ops).map_err(error)?;
        let digest = sha256_hex(&p.encode()?);
        let title = format!("{} r{}", p.level().source().part.part_id, p.generation());
        let header = format!(
            "({DISCLAIMER})\n({title} mm)\n(PROJECT {digest})\n(STEP {})\n(STOCK {} {} {z} OFFSET {x} {y})",
            sha256_hex(p.step_bytes()),
            w + 24.,
            h + 24.
        );
        let nc =
            export_gcode_rs274(&plan)
                .map_err(error)?
                .replacen("%\n", &format!("%\n{header}\n"), 1);
        let parsed = parse_gcode_rs274(&nc).map_err(error)?;
        if !parsed.metric_mm || !parsed.absolute_mode || !parsed.has_program_end {
            return Err("Expected a complete metric absolute simulation".into());
        }
        let mut path = Vec::new();
        for m in parsed.moves {
            match m {
                ToolMove::Linear {
                    x: a, y: b, z: c, ..
                } => {
                    if !(R..=stock.max_x - R).contains(&a)
                        || !(R..=stock.max_y - R).contains(&b)
                        || !(-z..=0.).contains(&c)
                    {
                        return Err("Simulated motion outside stock".into());
                    }
                    if c == -z {
                        path.push([a, b]);
                    }
                }
                ToolMove::ArcCw { .. } | ToolMove::ArcCcw { .. } => {
                    return Err("Expected a linear profile".into());
                }
                _ => {}
            }
        }
        // Demand a closed, full-depth outline with the correct outward offset.
        if path.len() != 6
            || path.first() != path.last()
            || [
                [x - R, y - R],
                [x + w + R, y - R],
                [x + w + R, y + h + R],
                [x - R, y + h + R],
            ]
            .iter()
            .any(|corner| {
                !path
                    .iter()
                    .any(|pt| (pt[0] - corner[0]).abs() < 1e-6 && (pt[1] - corner[1]).abs() < 1e-6)
            })
        {
            return Err("Incomplete or misaligned CAM outline".into());
        }
        let report = simulate_and_verify_gcode(
            &nc,
            &stock,
            &tool,
            &ops,
            &BackplotConfig {
                cell_mm: 1.,
                gouge_tol_mm: 0.05,
            },
        )
        .map_err(error)?;
        if report.gouge_count != 0
            || report.rapid_crash_count != 0
            || (report.max_cut_depth_mm - z).abs() > 1e-6
            || report.removed_volume_mm3 <= 0.
        {
            return Err("Backplot failed stock simulation".into());
        }
        Ok(Self {
            title,
            digest,
            dims,
            offset,
            nc,
            path,
            report,
        })
    }

    fn drawing(&self) -> String {
        let [w, h, z] = self.dims;
        let [x, y] = self.offset;
        let sw = w + 24.;
        let sh = h + 24.;
        let points = self
            .path
            .iter()
            .map(|[a, b]| format!("{a},{}", sh - b))
            .collect::<Vec<_>>()
            .join(" ");
        // All geometry is millimetres at 1:1. The title block may be wider
        // than a short sample. SVG y increases down, unlike stock y.
        let width = (sw + 20.).max(260.);
        let height = sh + z + 80.;
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}mm" height="{height}mm" viewBox="0 0 {width} {height}">
<title>{title} / {DISCLAIMER}</title>
<g font-size="4" font-family="monospace">
<text x="10" y="8">{title} / {DISCLAIMER}</text>
<text x="10" y="15">PROJECT {digest}</text>
<text x="10" y="22">XYZ {w} x {h} x {z} mm / STOCK {sw} x {sh} x {z} mm / DATUM XY {x} {y} mm</text>
<text x="10" y="29">TOP / stock lower left, Z zero on top / orange = centerline / virtual diameter 6 mm</text>
<g transform="translate(10 35)">
<rect width="{sw}" height="{sh}" fill="#dce1e8"/>
<rect x="{x}" y="{top}" width="{w}" height="{h}" fill="#328578"/>
<polyline points="{points}" fill="none" stroke="#ec6317" stroke-width="0.5"/>
<text y="{label}">FRONT / X {w} mm / Z {z} mm</text>
<rect x="{x}" y="{front}" width="{w}" height="{z}" fill="#328578"/>
</g></g></svg>
"##,
            title = self.title,
            digest = self.digest,
            top = sh - y - h,
            label = sh + 9.,
            front = sh + 14.
        )
    }

    pub(crate) fn files(
        &self,
        p: &EngineeringProject,
        dir: &Path,
        verify: bool,
    ) -> Result<String, String> {
        let project = p.encode()?;
        if sha256_hex(&project) != self.digest {
            return Err("Study changed, run CAM again".into());
        }
        let drawing = self.drawing();
        let mut manifest = format!(
            "{DISCLAIMER}\n{}\nunits=mm\noffset_xy={} {}\n",
            self.title, self.offset[0], self.offset[1]
        );
        let files = [
            ("study.bs", project.as_slice()),
            ("part.step", p.step_bytes()),
            ("simulation.nc.txt", self.nc.as_bytes()),
            ("drawing.svg", drawing.as_bytes()),
        ];
        for (name, data) in &files {
            manifest.push_str(&format!("{}  {name}\n", sha256_hex(data)));
        }
        if verify {
            if !fs::symlink_metadata(dir).map_err(error)?.is_dir() {
                return Err("Expected a simulation directory".into());
            }
            for entry in fs::read_dir(dir).map_err(error)? {
                let name = entry.map_err(error)?.file_name();
                if name != "manifest.txt" && !files.iter().any(|(expected, _)| name == *expected) {
                    return Err(format!(
                        "Unexpected simulation file: {}",
                        name.to_string_lossy()
                    ));
                }
            }
        } else {
            fs::create_dir(dir).map_err(|e| format!("Choose a new simulation directory: {e}"))?;
        }
        // Manifest last. An interrupted export is detectably incomplete.
        for (name, data) in files
            .into_iter()
            .chain([("manifest.txt", manifest.as_bytes())])
        {
            let path = dir.join(name);
            if verify {
                let meta = fs::symlink_metadata(&path).map_err(|e| format!("{name}: {e}"))?;
                let mut bytes = Vec::new();
                if meta.is_file() && meta.len() == data.len() as u64 {
                    fs::File::open(&path)
                        .map_err(error)?
                        .take(data.len() as u64 + 1)
                        .read_to_end(&mut bytes)
                        .map_err(error)?;
                }
                if bytes != data {
                    return Err(format!("Stale or different simulation: {name}"));
                }
            } else {
                let mut file = fs::File::create_new(path).map_err(error)?;
                file.write_all(data)
                    .and_then(|_| file.sync_all())
                    .map_err(error)?;
            }
        }
        Ok(format!(
            "{} {}",
            if verify {
                "Verified simulation"
            } else {
                "Exported simulation"
            },
            dir.display()
        ))
    }

    pub(crate) fn present(&self, fb: &mut StudioFramebuffer) {
        let (left, top, width, height) = VIEWPORT_RECT;
        let clip = ClipRect {
            x0: left,
            y0: top,
            x1: left + width,
            y1: top + height,
        };
        let [w, h, z] = self.dims;
        let [x, y] = self.offset;
        let (sw, sh) = (w + 24., h + 24.);
        let scale = (842. / sw).min(246. / (sh + z));
        let px = |a: f64| left + 40 + (a * scale).round() as i32;
        let py = |b: f64| top + 112 + ((sh - b) * scale).round() as i32;
        let text = rgb(220, 228, 240);
        let accent = rgb(255, 171, 88);
        let r = &self.report;
        fb.fill_rect(left, top, width, height, rgb(15, 20, 29));
        fb.draw_text(
            left + 40,
            top + 20,
            2,
            &format!("{} / CAM", self.title),
            text,
        );
        fb.draw_text(left + 40, top + 47, 1, DISCLAIMER, accent);
        fb.draw_text(left+40,top+68,1,&format!("Stock {sw} x {sh} x {z} mm   /   Part {w} x {h} x {z} mm   /   XY origin {x} {y} mm"),text);
        fb.draw_text(
            left + 40,
            top + 86,
            1,
            "Top view   /   Grey stock    Teal part    Orange tool center path    +Y up",
            text,
        );
        fb.fill_rect(
            px(0.),
            py(sh),
            px(sw) - px(0.),
            py(0.) - py(sh),
            rgb(83, 99, 119),
        );
        fb.fill_rect(
            px(x),
            py(y + h),
            px(x + w) - px(x),
            py(y) - py(y + h),
            rgb(50, 133, 120),
        );
        for pair in self.path.windows(2) {
            let [a, b] = pair[0];
            let [c, d] = pair[1];
            fb.draw_line_clipped(px(a), py(b), px(c), py(d), accent, clip);
        }
        let front = py(0.) + 34;
        fb.draw_text(
            left + 40,
            front - 19,
            1,
            "X-Z section at part center   /   Outer waste remains on both sides",
            text,
        );
        let depth = (r.max_cut_depth_mm * scale).round() as i32;
        for (a, b, color) in [
            (0., x - 2. * R, rgb(83, 99, 119)),
            (x, x + w, rgb(50, 133, 120)),
            (x + w + 2. * R, sw, rgb(83, 99, 119)),
        ] {
            fb.fill_rect(px(a), front, px(b) - px(a), depth, color);
        }
        fb.draw_text(
            left + 40,
            top + 408,
            1,
            &format!(
                "Virtual diameter 6 mm   /   Depth {} mm   /   {} cut moves   /   {} rapid moves",
                r.max_cut_depth_mm, r.cut_move_count, r.rapid_move_count
            ),
            text,
        );
        fb.draw_text(
            left + 40,
            top + 432,
            1,
            &format!(
                "Backplot   {:.2} mm3 removed   /   {} gouges   /   {} rapid crashes",
                r.removed_volume_mm3, r.gouge_count, r.rapid_crash_count
            ),
            text,
        );
        fb.draw_text(
            left + 40,
            top + 456,
            1,
            "Outside profile only. Waste remains. No fixtures, tabs or machine model.",
            text,
        );
        fb.draw_text(
            left + 40,
            top + 480,
            1,
            &format!("Project SHA256   {}", self.digest),
            text,
        );
        fb.draw_text(left+40,top+508,1,"Export creates a new scratch directory. Use study_cam_export NEW_DIR to keep the result.",accent);
    }
}
