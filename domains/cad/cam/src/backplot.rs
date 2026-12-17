use std::f64::consts::TAU;

use crate::error::CamError;
use crate::gcode::parse_gcode_rs274;
use crate::toolpath::{
    ContourSide, DrillRetractMode, Operation, StockSpec, ToolMove, ToolProfile, ToolSpec,
};

const MAX_GRID_CELLS: usize = 1_048_576;

#[derive(Debug, Clone, PartialEq)]
pub struct BackplotConfig {
    pub cell_mm: f64,
    pub gouge_tol_mm: f64,
}

impl Default for BackplotConfig {
    fn default() -> Self {
        Self {
            cell_mm: 0.25,
            gouge_tol_mm: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BackplotReport {
    pub cut_min: [f64; 3],
    pub cut_max: [f64; 3],
    pub removed_volume_mm3: f64,
    pub max_cut_depth_mm: f64,
    pub rapid_move_count: usize,
    pub cut_move_count: usize,
    pub gouge_count: usize,
    pub rapid_crash_count: usize,
}

pub fn simulate_and_verify_gcode(
    gcode_text: &str,
    stock: &StockSpec,
    tool: &ToolSpec,
    operations: &[Operation],
    cfg: &BackplotConfig,
) -> Result<BackplotReport, CamError> {
    if !cfg.cell_mm.is_finite() || !cfg.gouge_tol_mm.is_finite() {
        return Err(CamError::non_finite("BackplotConfig"));
    }
    if cfg.cell_mm <= 0.0 || cfg.gouge_tol_mm <= 0.0 {
        return Err(CamError::invalid_input(
            "BackplotConfig",
            "cell_mm and gouge_tol_mm must be > 0",
        ));
    }
    if !stock.min_x.is_finite()
        || !stock.max_x.is_finite()
        || !stock.min_y.is_finite()
        || !stock.max_y.is_finite()
        || !stock.top_z.is_finite()
        || !stock.bottom_z.is_finite()
        || stock.max_x <= stock.min_x
        || stock.max_y <= stock.min_y
        || stock.top_z <= stock.bottom_z
    {
        return Err(CamError::invalid_input("StockSpec", "invalid stock bounds"));
    }
    if !tool.diameter_mm.is_finite() || tool.diameter_mm <= 0.0 || tool.tool_number == 0 {
        return Err(CamError::invalid_input(
            "ToolSpec",
            "invalid tool specification",
        ));
    }
    if tool.profile != ToolProfile::FlatEndMill {
        return Err(CamError::invalid_input(
            "ToolSpec::profile",
            "the 2.5D heightmap backplot models a flat end mill only; verify ball-nose \
             toolpaths with simulate_and_verify_surface_gcode",
        ));
    }
    if operations.is_empty() {
        return Err(CamError::invalid_input(
            "operations",
            "at least one operation required for backplot verification",
        ));
    }
    for op in operations {
        let (zt, zb) = match op {
            Operation::Contour2D {
                z_top, z_bottom, ..
            }
            | Operation::Pocket2D {
                z_top, z_bottom, ..
            }
            | Operation::FaceMill {
                z_top, z_bottom, ..
            } => (*z_top, *z_bottom),
            Operation::Drill {
                holes,
                z_top,
                z_bottom,
                retract_z,
                ..
            } => {
                if holes.is_empty() {
                    return Err(CamError::invalid_input(
                        "Operation::Drill",
                        "at least one drill hole required for backplot verification",
                    ));
                }
                if !retract_z.is_finite() || *retract_z <= *z_top {
                    return Err(CamError::invalid_input(
                        "Operation::Drill",
                        format!("invalid drill retract_z={retract_z} for z_top={z_top}"),
                    ));
                }
                (*z_top, *z_bottom)
            }
            Operation::Surface3Axis { .. } => {
                return Err(CamError::invalid_input(
                    "Operation::Surface3Axis",
                    "3-axis surfacing must be verified against its target surface mesh with \
                     simulate_and_verify_surface_gcode",
                ));
            }
        };
        if !zt.is_finite() || !zb.is_finite() {
            return Err(CamError::non_finite("operation Z"));
        }
        if zb >= zt || zb < stock.bottom_z || zt > stock.top_z {
            return Err(CamError::invalid_input(
                "operation Z",
                format!("invalid operation Z span [{zb}, {zt}]"),
            ));
        }
    }

    let width = stock.max_x - stock.min_x;
    let height = stock.max_y - stock.min_y;
    let nx = (width / cfg.cell_mm).ceil().max(1.0) as usize;
    let ny = (height / cfg.cell_mm).ceil().max(1.0) as usize;
    let total_cells = nx
        .checked_mul(ny)
        .ok_or_else(|| CamError::resource_limit("backplot grid size overflow"))?;
    if total_cells > MAX_GRID_CELLS {
        return Err(CamError::resource_limit(format!(
            "backplot grid {nx}x{ny} = {total_cells} cells exceeds {MAX_GRID_CELLS}"
        )));
    }

    let dx_cell = width / nx as f64;
    let dy_cell = height / ny as f64;
    let cell_area = dx_cell * dy_cell;

    let mut heightmap = vec![stock.top_z; total_cells];
    let mut keepout_z = vec![stock.top_z; total_cells];
    let tool_r = tool.radius_mm();

    for iy in 0..ny {
        let cy = stock.min_y + (iy as f64 + 0.5) * dy_cell;
        for ix in 0..nx {
            let cx = stock.min_x + (ix as f64 + 0.5) * dx_cell;
            let p = [cx, cy];
            let mut kz = stock.top_z;
            for op in operations {
                match op {
                    Operation::Contour2D {
                        profile,
                        side,
                        z_bottom,
                        ..
                    } => match side {
                        ContourSide::Outer => {
                            if !profile.contains_point(p) {
                                kz = kz.min(*z_bottom);
                            }
                        }
                        ContourSide::Inner => {
                            if profile.contains_point(p) {
                                kz = kz.min(*z_bottom);
                            }
                        }
                    },
                    Operation::Pocket2D {
                        boundary,
                        islands,
                        z_bottom,
                        ..
                    } => {
                        if boundary.contains_point(p)
                            && !islands.iter().any(|isl| isl.contains_point(p))
                        {
                            kz = kz.min(*z_bottom);
                        }
                    }
                    Operation::FaceMill {
                        boundary, z_bottom, ..
                    } => {
                        if boundary.contains_point(p)
                            || boundary.min_edge_distance(p) <= tool_r + 1e-6
                        {
                            kz = kz.min(*z_bottom);
                        }
                    }
                    Operation::Drill {
                        holes, z_bottom, ..
                    } => {
                        for h in holes {
                            let hole_r = h.diameter_mm.map_or(tool_r, |d| 0.5 * d).max(tool_r);
                            if (cx - h.x).hypot(cy - h.y) <= hole_r + 1e-6 {
                                kz = kz.min(*z_bottom);
                            }
                        }
                    }
                    // Rejected during operation validation above.
                    Operation::Surface3Axis { .. } => {}
                }
            }
            keepout_z[iy * nx + ix] = kz;
        }
    }

    let (rapid_move_count, cut_move_count) = simulate_moves_on_grid(
        gcode_text,
        stock,
        tool,
        cfg,
        nx,
        ny,
        dx_cell,
        dy_cell,
        &keepout_z,
        &mut heightmap,
        false,
    )?;

    let mut cut_min = [f64::INFINITY; 3];
    let mut cut_max = [f64::NEG_INFINITY; 3];
    let mut removed_volume_mm3 = 0.0_f64;
    let mut any_cut = false;

    for iy in 0..ny {
        let cy = stock.min_y + (iy as f64 + 0.5) * dy_cell;
        for ix in 0..nx {
            let cx = stock.min_x + (ix as f64 + 0.5) * dx_cell;
            let z = heightmap[iy * nx + ix];
            if z < stock.top_z - 1e-9 {
                any_cut = true;
                removed_volume_mm3 += (stock.top_z - z) * cell_area;
                cut_min[0] = cut_min[0].min(cx);
                cut_max[0] = cut_max[0].max(cx);
                cut_min[1] = cut_min[1].min(cy);
                cut_max[1] = cut_max[1].max(cy);
                cut_min[2] = cut_min[2].min(z);
                cut_max[2] = cut_max[2].max(z);
            }
        }
    }

    if !any_cut || cut_move_count == 0 {
        return Err(CamError::VerificationFailed {
            detail: "no material was cut during backplot simulation".to_string(),
        });
    }

    let max_cut_depth_mm = stock.top_z - cut_min[2];

    // Verify machined bounds against union of operations.
    let mut exp_min_x = f64::INFINITY;
    let mut exp_min_y = f64::INFINITY;
    let mut exp_max_x = f64::NEG_INFINITY;
    let mut exp_max_y = f64::NEG_INFINITY;
    let mut exp_min_z = f64::INFINITY;

    for op in operations {
        match op {
            Operation::Contour2D {
                profile,
                side,
                z_bottom,
                ..
            } => {
                let (bmin, bmax) = profile.bounds();
                let expand = match side {
                    ContourSide::Outer => tool.diameter_mm,
                    ContourSide::Inner => 0.0,
                };
                exp_min_x = exp_min_x.min(bmin[0] - expand);
                exp_min_y = exp_min_y.min(bmin[1] - expand);
                exp_max_x = exp_max_x.max(bmax[0] + expand);
                exp_max_y = exp_max_y.max(bmax[1] + expand);
                exp_min_z = exp_min_z.min(*z_bottom);
            }
            Operation::Pocket2D {
                boundary, z_bottom, ..
            } => {
                let (bmin, bmax) = boundary.bounds();
                exp_min_x = exp_min_x.min(bmin[0]);
                exp_min_y = exp_min_y.min(bmin[1]);
                exp_max_x = exp_max_x.max(bmax[0]);
                exp_max_y = exp_max_y.max(bmax[1]);
                exp_min_z = exp_min_z.min(*z_bottom);
            }
            Operation::FaceMill {
                boundary, z_bottom, ..
            } => {
                let (bmin, bmax) = boundary.bounds();
                exp_min_x = exp_min_x.min((bmin[0] - tool_r).max(stock.min_x));
                exp_min_y = exp_min_y.min((bmin[1] - tool_r).max(stock.min_y));
                exp_max_x = exp_max_x.max((bmax[0] + tool_r).min(stock.max_x));
                exp_max_y = exp_max_y.max((bmax[1] + tool_r).min(stock.max_y));
                exp_min_z = exp_min_z.min(*z_bottom);
            }
            Operation::Drill {
                holes, z_bottom, ..
            } => {
                for h in holes {
                    exp_min_x = exp_min_x.min((h.x - tool_r).max(stock.min_x));
                    exp_min_y = exp_min_y.min((h.y - tool_r).max(stock.min_y));
                    exp_max_x = exp_max_x.max((h.x + tool_r).min(stock.max_x));
                    exp_max_y = exp_max_y.max((h.y + tool_r).min(stock.max_y));
                }
                exp_min_z = exp_min_z.min(*z_bottom);
            }
            // Rejected during operation validation above.
            Operation::Surface3Axis { .. } => {}
        }
    }

    let xy_bound_tol = cfg.cell_mm + cfg.gouge_tol_mm;
    if (cut_min[0] - exp_min_x).abs() > xy_bound_tol
        || (cut_max[0] - exp_max_x).abs() > xy_bound_tol
        || (cut_min[1] - exp_min_y).abs() > xy_bound_tol
        || (cut_max[1] - exp_max_y).abs() > xy_bound_tol
    {
        return Err(CamError::VerificationFailed {
            detail: format!(
                "machined XY bounds [{:.3}..{:.3}, {:.3}..{:.3}] do not match expected [{exp_min_x:.3}..{exp_max_x:.3}, {exp_min_y:.3}..{exp_max_y:.3}] within tol {xy_bound_tol:.3}",
                cut_min[0], cut_max[0], cut_min[1], cut_max[1]
            ),
        });
    }
    if (cut_min[2] - exp_min_z).abs() > cfg.gouge_tol_mm {
        return Err(CamError::VerificationFailed {
            detail: format!(
                "machined min_z {:.4} != expected {exp_min_z:.4} within tol {:.4}",
                cut_min[2], cfg.gouge_tol_mm
            ),
        });
    }

    Ok(BackplotReport {
        cut_min,
        cut_max,
        removed_volume_mm3,
        max_cut_depth_mm,
        rapid_move_count,
        cut_move_count,
        gouge_count: 0,
        rapid_crash_count: 0,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn simulate_moves_on_grid(
    gcode_text: &str,
    stock: &StockSpec,
    tool: &ToolSpec,
    cfg: &BackplotConfig,
    nx: usize,
    ny: usize,
    dx_cell: f64,
    dy_cell: f64,
    keepout_z: &[f64],
    heightmap: &mut [f64],
    strict_descending_rapid: bool,
) -> Result<(usize, usize), CamError> {
    let program = parse_gcode_rs274(gcode_text)?;
    let r = tool.radius_mm();
    let xy_tol = cfg.gouge_tol_mm.min(1e-3);
    let eff_r = (r - xy_tol).max(0.0);
    let step_max = (cfg.cell_mm * 0.4).max(1e-3);

    let grid = GridMeta {
        stock,
        nx,
        ny,
        dx_cell,
        dy_cell,
        r,
        eff_r,
        gouge_tol: cfg.gouge_tol_mm,
    };

    let mut cur = [0.0_f64, 0.0_f64, stock.top_z];
    let mut canned_initial_z: Option<f64> = None;
    let mut rapid_move_count = 0usize;
    let mut cut_move_count = 0usize;

    for mv in &program.moves {
        match *mv {
            ToolMove::SpindleOn { .. } | ToolMove::SpindleOff | ToolMove::ProgramEnd => {
                canned_initial_z = None;
            }
            ToolMove::CycleCancel => {
                canned_initial_z = None;
            }
            ToolMove::Rapid { x, y, z } => {
                canned_initial_z = None;
                rapid_move_count += 1;
                check_rapid_move(
                    &grid,
                    heightmap,
                    cur,
                    [x, y, z],
                    step_max,
                    strict_descending_rapid,
                )?;
                cur = [x, y, z];
            }
            ToolMove::Linear { x, y, z, .. } => {
                canned_initial_z = None;
                cut_move_count += 1;
                let dx = x - cur[0];
                let dy = y - cur[1];
                let dz = z - cur[2];
                let dist = dx.hypot(dy).hypot(dz);
                let steps = ((dist / step_max).ceil() as usize).max(1);
                for s in 0..=steps {
                    let t = s as f64 / steps as f64;
                    let sx = cur[0] + t * dx;
                    let sy = cur[1] + t * dy;
                    let sz = cur[2] + t * dz;
                    apply_cut_sample(&grid, keepout_z, heightmap, sx, sy, sz)?;
                }
                cur = [x, y, z];
            }
            ToolMove::ArcCw { x, y, z, i, j, .. } => {
                canned_initial_z = None;
                cut_move_count += 1;
                sweep_arc(
                    &grid,
                    keepout_z,
                    heightmap,
                    cur,
                    [x, y, z],
                    i,
                    j,
                    false,
                    step_max,
                )?;
                cur = [x, y, z];
            }
            ToolMove::ArcCcw { x, y, z, i, j, .. } => {
                canned_initial_z = None;
                cut_move_count += 1;
                sweep_arc(
                    &grid,
                    keepout_z,
                    heightmap,
                    cur,
                    [x, y, z],
                    i,
                    j,
                    true,
                    step_max,
                )?;
                cur = [x, y, z];
            }
            ToolMove::DrillStandard {
                x,
                y,
                z,
                retract_z,
                retract_mode,
                ..
            } => {
                let init_z = *canned_initial_z.get_or_insert(cur[2]);
                let (dr, dc) = simulate_drill_cycle_move(
                    &grid,
                    keepout_z,
                    heightmap,
                    cur,
                    [x, y],
                    z,
                    retract_z,
                    None,
                    step_max,
                    strict_descending_rapid,
                )?;
                rapid_move_count += dr;
                cut_move_count += dc;
                cur = [
                    x,
                    y,
                    match retract_mode {
                        DrillRetractMode::InitialLevel => init_z,
                        DrillRetractMode::RPlane => retract_z,
                    },
                ];
            }
            ToolMove::DrillPeck {
                x,
                y,
                z,
                retract_z,
                peck_q,
                retract_mode,
                ..
            } => {
                let init_z = *canned_initial_z.get_or_insert(cur[2]);
                let (dr, dc) = simulate_drill_cycle_move(
                    &grid,
                    keepout_z,
                    heightmap,
                    cur,
                    [x, y],
                    z,
                    retract_z,
                    Some(peck_q),
                    step_max,
                    strict_descending_rapid,
                )?;
                rapid_move_count += dr;
                cut_move_count += dc;
                cur = [
                    x,
                    y,
                    match retract_mode {
                        DrillRetractMode::InitialLevel => init_z,
                        DrillRetractMode::RPlane => retract_z,
                    },
                ];
            }
        }
    }

    Ok((rapid_move_count, cut_move_count))
}

fn check_rapid_move(
    grid: &GridMeta<'_>,
    heightmap: &[f64],
    cur: [f64; 3],
    target: [f64; 3],
    step_max: f64,
    strict_descending_rapid: bool,
) -> Result<(), CamError> {
    let dx = target[0] - cur[0];
    let dy = target[1] - cur[1];
    let dz = target[2] - cur[2];

    if dx.abs() <= 1e-9 && dy.abs() <= 1e-9 {
        if dz > 0.0 {
            if let Some(lmin) = local_min_heightmap(grid, heightmap, cur[0], cur[1])
                && cur[2] < lmin - 1e-6
            {
                return Err(CamError::RapidCrashDetected {
                    x: cur[0],
                    y: cur[1],
                    z: cur[2],
                    detail: format!(
                        "vertical rapid retract started inside material (z={:.4} < {lmin:.4})",
                        cur[2]
                    ),
                });
            }
        } else if dz < -1e-9 {
            let local_z = if strict_descending_rapid {
                local_max_heightmap(grid, heightmap, target[0], target[1])
            } else {
                local_min_heightmap(grid, heightmap, target[0], target[1])
            };
            if let Some(lz) = local_z
                && target[2] < lz - 1e-6
            {
                return Err(CamError::RapidCrashDetected {
                    x: target[0],
                    y: target[1],
                    z: target[2],
                    detail: format!(
                        "descending rapid plunge crashed into material (z={:.4} < {lz:.4})",
                        target[2]
                    ),
                });
            }
        }
    } else {
        let dist = dx.hypot(dy).hypot(dz);
        let steps = ((dist / step_max).ceil() as usize).max(1);
        for s in 0..=steps {
            let t = s as f64 / steps as f64;
            let sx = cur[0] + t * dx;
            let sy = cur[1] + t * dy;
            let sz = cur[2] + t * dz;

            if let Some(lmin) = local_min_heightmap(grid, heightmap, sx, sy)
                && sz < lmin - 1e-6
            {
                return Err(CamError::RapidCrashDetected {
                    x: sx,
                    y: sy,
                    z: sz,
                    detail: format!("lateral rapid crashed into material (z={sz:.4} < {lmin:.4})"),
                });
            }
            if sx >= grid.stock.min_x - grid.r - 1e-9
                && sx <= grid.stock.max_x + grid.r + 1e-9
                && sy >= grid.stock.min_y - grid.r - 1e-9
                && sy <= grid.stock.max_y + grid.r + 1e-9
                && sz <= grid.stock.top_z + 1e-6
            {
                return Err(CamError::RapidCrashDetected {
                    x: sx,
                    y: sy,
                    z: sz,
                    detail: format!(
                        "lateral rapid over stock at z={sz:.4} <= stock.top_z={:.4}",
                        grid.stock.top_z
                    ),
                });
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn simulate_drill_cycle_move(
    grid: &GridMeta<'_>,
    keepout_z: &[f64],
    heightmap: &mut [f64],
    cur: [f64; 3],
    xy: [f64; 2],
    z_bottom: f64,
    retract_z: f64,
    peck_q: Option<f64>,
    step_max: f64,
    strict_descending_rapid: bool,
) -> Result<(usize, usize), CamError> {
    let mut rapids = 0usize;
    let mut cuts = 0usize;
    let [x, y] = xy;

    // 1. Lateral rapid positioning at current clearance Z if needed.
    if (x - cur[0]).hypot(y - cur[1]) > 1e-9 {
        rapids += 1;
        check_rapid_move(
            grid,
            heightmap,
            cur,
            [x, y, cur[2]],
            step_max,
            strict_descending_rapid,
        )?;
    }

    // 2. Vertical rapid descent from cur[2] to R plane (must not crash into uncut material).
    if (retract_z - cur[2]).abs() > 1e-9 {
        rapids += 1;
        check_rapid_move(
            grid,
            heightmap,
            [x, y, cur[2]],
            [x, y, retract_z],
            step_max,
            strict_descending_rapid,
        )?;
    }

    // 3. Feed plunge (G81 single stroke or G83 peck increments).
    match peck_q {
        None => {
            cuts += 1;
            let dz = (retract_z - z_bottom).abs();
            let steps = ((dz / step_max).ceil() as usize).max(1);
            for s in 0..=steps {
                let t = s as f64 / steps as f64;
                let sz = retract_z + t * (z_bottom - retract_z);
                apply_cut_sample(grid, keepout_z, heightmap, x, y, sz)?;
            }
        }
        Some(q) => {
            if !q.is_finite() || q <= 0.0 {
                return Err(CamError::invalid_input(
                    "DrillPeck",
                    format!("peck increment Q={q} must be finite and > 0"),
                ));
            }
            let mut cur_depth = retract_z;
            while cur_depth > z_bottom + 1e-9 {
                let next_depth = (cur_depth - q).max(z_bottom);
                cuts += 1;
                let dz = (cur_depth - next_depth).abs();
                let steps = ((dz / step_max).ceil() as usize).max(1);
                for s in 0..=steps {
                    let t = s as f64 / steps as f64;
                    let sz = cur_depth + t * (next_depth - cur_depth);
                    apply_cut_sample(grid, keepout_z, heightmap, x, y, sz)?;
                }
                // Rapid retract to R plane to clear chips.
                rapids += 1;
                if next_depth > z_bottom + 1e-9 {
                    // Rapid back down inside already-cleared bore to just above previous depth.
                    let reenter_z = (next_depth + 0.5).min(retract_z);
                    rapids += 1;
                    check_rapid_move(
                        grid,
                        heightmap,
                        [x, y, retract_z],
                        [x, y, reenter_z],
                        step_max,
                        strict_descending_rapid,
                    )?;
                }
                cur_depth = next_depth;
            }
        }
    }

    // 4. Final rapid retract out of hole.
    rapids += 1;
    Ok((rapids, cuts))
}

struct GridMeta<'a> {
    stock: &'a StockSpec,
    nx: usize,
    ny: usize,
    dx_cell: f64,
    dy_cell: f64,
    r: f64,
    eff_r: f64,
    gouge_tol: f64,
}

fn cell_window(grid: &GridMeta<'_>, x: f64, y: f64) -> Option<(usize, usize, usize, usize)> {
    let min_x = x - grid.r;
    let max_x = x + grid.r;
    let min_y = y - grid.r;
    let max_y = y + grid.r;
    if max_x < grid.stock.min_x
        || min_x > grid.stock.max_x
        || max_y < grid.stock.min_y
        || min_y > grid.stock.max_y
    {
        return None;
    }
    let ix0 = (((min_x - grid.stock.min_x) / grid.dx_cell).floor() as isize).max(0) as usize;
    let ix1 = (((max_x - grid.stock.min_x) / grid.dx_cell).ceil() as usize).min(grid.nx);
    let iy0 = (((min_y - grid.stock.min_y) / grid.dy_cell).floor() as isize).max(0) as usize;
    let iy1 = (((max_y - grid.stock.min_y) / grid.dy_cell).ceil() as usize).min(grid.ny);
    if ix0 >= ix1 || iy0 >= iy1 {
        None
    } else {
        Some((ix0, ix1, iy0, iy1))
    }
}

fn local_min_heightmap(grid: &GridMeta<'_>, heightmap: &[f64], x: f64, y: f64) -> Option<f64> {
    let (ix0, ix1, iy0, iy1) = cell_window(grid, x, y)?;
    let r_sq = grid.eff_r * grid.eff_r;
    let mut best = f64::INFINITY;
    let mut found = false;
    for iy in iy0..iy1 {
        let cy = grid.stock.min_y + (iy as f64 + 0.5) * grid.dy_cell;
        let dy = cy - y;
        for ix in ix0..ix1 {
            let cx = grid.stock.min_x + (ix as f64 + 0.5) * grid.dx_cell;
            let dx = cx - x;
            if dx * dx + dy * dy <= r_sq {
                found = true;
                best = best.min(heightmap[iy * grid.nx + ix]);
            }
        }
    }
    if found { Some(best) } else { None }
}

fn local_max_heightmap(grid: &GridMeta<'_>, heightmap: &[f64], x: f64, y: f64) -> Option<f64> {
    let (ix0, ix1, iy0, iy1) = cell_window(grid, x, y)?;
    let r_sq = grid.eff_r * grid.eff_r;
    let mut best = f64::NEG_INFINITY;
    let mut found = false;
    for iy in iy0..iy1 {
        let cy = grid.stock.min_y + (iy as f64 + 0.5) * grid.dy_cell;
        let dy = cy - y;
        for ix in ix0..ix1 {
            let cx = grid.stock.min_x + (ix as f64 + 0.5) * grid.dx_cell;
            let dx = cx - x;
            if dx * dx + dy * dy <= r_sq {
                found = true;
                best = best.max(heightmap[iy * grid.nx + ix]);
            }
        }
    }
    if found { Some(best) } else { None }
}

fn apply_cut_sample(
    grid: &GridMeta<'_>,
    keepout_z: &[f64],
    heightmap: &mut [f64],
    x: f64,
    y: f64,
    z: f64,
) -> Result<(), CamError> {
    let Some((ix0, ix1, iy0, iy1)) = cell_window(grid, x, y) else {
        return Ok(());
    };
    let r_sq = grid.eff_r * grid.eff_r;
    for iy in iy0..iy1 {
        let cy = grid.stock.min_y + (iy as f64 + 0.5) * grid.dy_cell;
        let dy = cy - y;
        for ix in ix0..ix1 {
            let cx = grid.stock.min_x + (ix as f64 + 0.5) * grid.dx_cell;
            let dx = cx - x;
            if dx * dx + dy * dy <= r_sq {
                let idx = iy * grid.nx + ix;
                let kz = keepout_z[idx];
                if z < kz - grid.gouge_tol {
                    return Err(CamError::GougeDetected {
                        x: cx,
                        y: cy,
                        z,
                        excess_mm: kz - z,
                        detail: format!(
                            "tool at z={z:.4} gouged keepout floor {kz:.4} at ({cx:.3}, {cy:.3})"
                        ),
                    });
                }
                if z < heightmap[idx] {
                    heightmap[idx] = z;
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn sweep_arc(
    grid: &GridMeta<'_>,
    keepout_z: &[f64],
    heightmap: &mut [f64],
    start: [f64; 3],
    end: [f64; 3],
    i: f64,
    j: f64,
    ccw: bool,
    step_max: f64,
) -> Result<(), CamError> {
    let cx = start[0] + i;
    let cy = start[1] + j;
    let radius = i.hypot(j);
    let a0 = (start[1] - cy).atan2(start[0] - cx);
    let a1 = (end[1] - cy).atan2(end[0] - cx);
    let mut da = a1 - a0;
    if ccw {
        while da <= 1e-9 {
            da += TAU;
        }
        while da > TAU + 1e-9 {
            da -= TAU;
        }
    } else {
        while da >= -1e-9 {
            da -= TAU;
        }
        while da < -TAU - 1e-9 {
            da += TAU;
        }
    }
    let arc_len = (radius * da.abs()).hypot(end[2] - start[2]);
    let steps = ((arc_len / step_max).ceil() as usize).max(4);
    for s in 0..=steps {
        let t = s as f64 / steps as f64;
        let ang = a0 + t * da;
        let sx = cx + radius * ang.cos();
        let sy = cy + radius * ang.sin();
        let sz = start[2] + t * (end[2] - start[2]);
        apply_cut_sample(grid, keepout_z, heightmap, sx, sy, sz)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Polygon2D;
    use crate::toolpath::PocketStrategy;

    #[test]
    fn descending_rapid_uses_local_min_for_legacy_and_local_max_for_strict_mode() {
        let stock = StockSpec::new(0.0, 20.0, 0.0, 20.0, 0.0, -10.0).unwrap();
        let tool = ToolSpec::new(1, 6.0, 25.0).unwrap();
        let cfg = BackplotConfig {
            cell_mm: 0.5,
            gouge_tol_mm: 0.05,
        };
        let nx = 40usize;
        let ny = 40usize;
        let dx_cell = 20.0 / nx as f64;
        let dy_cell = 20.0 / ny as f64;
        let r = tool.radius_mm();
        let grid = GridMeta {
            stock: &stock,
            nx,
            ny,
            dx_cell,
            dy_cell,
            r,
            eff_r: (r - cfg.gouge_tol_mm.min(1e-3)).max(0.0),
            gouge_tol: cfg.gouge_tol_mm,
        };

        // Left half of tool footprint at (10, 10) is already cut to z=-4.0; right half is uncut at z=0.0.
        let mut heightmap = vec![0.0_f64; nx * ny];
        for iy in 0..ny {
            for ix in 0..(nx / 2) {
                heightmap[iy * nx + ix] = -4.0;
            }
        }

        // Descending vertical rapid to z=-2.0 sits between local_min (-4.0) and local_max (0.0).
        check_rapid_move(
            &grid,
            &heightmap,
            [10.0, 10.0, 5.0],
            [10.0, 10.0, -2.0],
            0.2,
            false,
        )
        .expect("legacy simulate_and_verify_gcode preserves local_min descending rapid check");

        let err = check_rapid_move(
            &grid,
            &heightmap,
            [10.0, 10.0, 5.0],
            [10.0, 10.0, -2.0],
            0.2,
            true,
        )
        .unwrap_err();
        assert!(
            matches!(err, CamError::RapidCrashDetected { .. }),
            "strict B-rep mode must reject descending rapid below local_max: {err:?}"
        );
    }

    #[test]
    fn legacy_backplot_does_not_clamp_pocket_expected_bounds_to_stock() {
        let stock = StockSpec::new(0.0, 40.0, 0.0, 40.0, 0.0, -10.0).unwrap();
        let tool = ToolSpec::new(1, 6.0, 25.0).unwrap();
        let cfg = BackplotConfig {
            cell_mm: 0.5,
            gouge_tol_mm: 0.05,
        };
        // Pocket extends past stock.max_x (45.0 > 40.0), while G-code only cuts inside stock [0..40].
        let ops = vec![Operation::Pocket2D {
            boundary: Polygon2D::rect(10.0, 10.0, 45.0, 30.0).unwrap(),
            islands: vec![],
            strategy: PocketStrategy::ZigZag,
            z_top: 0.0,
            z_bottom: -2.0,
        }];
        let gcode = "\
%
G21
G90
M03 S12000
G00 Z5.0
G00 X13.0 Y13.0 Z5.0
G01 Z-2.0 F200.0
G01 X37.0 Y13.0 Z-2.0 F600.0
G01 X37.0 Y27.0 Z-2.0 F600.0
G01 X13.0 Y27.0 Z-2.0 F600.0
G01 X13.0 Y13.0 Z-2.0 F600.0
G00 Z5.0
M05
M30
%
";
        let err = simulate_and_verify_gcode(gcode, &stock, &tool, &ops, &cfg).unwrap_err();
        assert!(
            matches!(err, CamError::VerificationFailed { .. }),
            "unclamped expected bounds must flag mismatch against 45.0: {err:?}"
        );
    }
}
