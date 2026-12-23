//! Live board thermal, Sim case and CAD surface studies.

use std::path::Path;

use asset_db::AssetDb;

use super::{LiveOutput, LiveRun, run_name};
use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::cad_authoring::approximate_fem_status;
use crate::cad_fem_bridge::StructuralMaterialSpec;
use crate::cad_workspace::CadWorkspace;
use crate::eda_cad_thermal_bridge::{self, EdaThermalBridgeSpec};
use crate::iw6_script::{parse_count, parse_f64};
use crate::live_adapters::cad_solid::{
    BoxSide, CadSolidFemSpec, Load, OpenCadPart, Region, Support, run_cad_surface_fem,
    tessellate_open_part,
};
use crate::live_adapters::eda_thermal::{
    ComponentThermalInput, EdaThermalAdapterConfig, eda_thermal_spec_from_document,
};
use crate::live_adapters::sim_case::{self, SimCaseSpec};

pub(super) fn prepare_eda_thermal(
    app: &DesktopStudioApp,
    name: &str,
    loads: &[&str],
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let board = app
        .eda_board_doc()
        .ok_or("no board document is open (use eda_doc_open or eda_doc_new_reference)")?;
    let mut config = EdaThermalAdapterConfig::for_board_size(board.width_mm, board.height_mm);
    config.name_override = Some(name.clone());
    for load in loads {
        add_board_load(&mut config, load)?;
    }
    let spec = eda_thermal_spec_from_document(board, &config).map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "eda",
        name,
        bridge: Box::new(move |ctx, dir, db| run_eda_thermal(ctx, &spec, dir, db)),
    })
}

/// Adds `refdes=watts:height_mm`, `refdes=watts:height_mm:width_mm:depth_mm` or
/// `@net=amps`.
fn add_board_load(config: &mut EdaThermalAdapterConfig, load: &str) -> Result<(), String> {
    let bad = || {
        format!(
            "bad load '{load}' (expected refdes=watts:height_mm[:width_mm:depth_mm] or @net=amps)"
        )
    };
    let (target, values) = load.rsplit_once('=').ok_or_else(bad)?;
    let known = if let Some(net) = target.strip_prefix('@') {
        let amps = parse_f64(values, "current")?;
        config.net_currents_a.insert(net.to_owned(), amps).is_some()
    } else {
        let values = values
            .split(':')
            .map(|value| parse_f64(value, "component load"))
            .collect::<Result<Vec<_>, _>>()?;
        let input = match values[..] {
            [watts, height] => ComponentThermalInput::new(watts, height),
            [watts, height, width, depth] => {
                ComponentThermalInput::with_body_size(watts, height, width, depth)
            }
            _ => return Err(bad()),
        };
        config
            .component_loads
            .insert(target.to_owned(), input)
            .is_some()
    };
    if known {
        return Err(format!("'{target}' is given twice"));
    }
    Ok(())
}

fn run_eda_thermal(
    ctx: &BridgeJobContext<'_>,
    spec: &EdaThermalBridgeSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "solving board temperatures")?;
    let out = eda_cad_thermal_bridge::run_eda_cad_thermal_bridge(spec, dir, db)
        .map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting thermal results")?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    Ok(LiveOutput {
        reply: format!(
            "manifest={};heatmap={};passed={};max_c={:.3};power_w={:.3}",
            uri("manifest"),
            uri("heatmap"),
            out.passed,
            out.thermal.max_c,
            out.thermal.total_power_w
        ),
        status: format!(
            "Live EDA thermal {}: max {:.1} C, {}",
            out.name,
            out.thermal.max_c,
            if out.passed { "pass" } else { "fail" }
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

pub(super) fn prepare_sim_case(
    app: &DesktopStudioApp,
    name: &str,
    option: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let check_mesh = match option {
        None => false,
        Some(&"check_mesh") => true,
        Some(other) => {
            return Err(format!(
                "bad sim_live_case option '{other}' (expected check_mesh)"
            ));
        }
    };
    let spec = sim_case::extract_sim_case_spec(&name, &app.workspace.interactive.sim, check_mesh)
        .map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "sim",
        name,
        bridge: Box::new(move |ctx, dir, db| run_sim_case_live(ctx, &spec, dir, db)),
    })
}

fn run_sim_case_live(
    ctx: &BridgeJobContext<'_>,
    spec: &SimCaseSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "solving the open Sim case")?;
    let out = sim_case::run_sim_case(spec, dir, db).map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting beam results")?;
    Ok(LiveOutput {
        reply: format!(
            "manifest={};solution={};profile={};case={};tets={};dofs={};max_deflection_mm={:.6};max_stress_mpa={:.3};check_mesh={};converged={}",
            out.manifest.uri,
            out.beam_solution.uri,
            out.profile_csv.uri,
            out.case_name,
            out.solution.tet_count,
            out.solution.dof_count,
            out.max_deflection_mm,
            out.max_stress_mpa,
            out.check_mesh,
            out.solution.mesh_convergence_verified,
        ),
        status: format!(
            "Live Sim {}: {} ({} tets, d={:.2}mm, stress={:.1}MPa)",
            out.name,
            out.case_name,
            out.solution.tet_count,
            out.max_deflection_mm,
            out.max_stress_mpa,
        ),
        files: vec![
            (out.beam_solution.uri, out.beam_solution.path),
            (out.profile_csv.uri, out.profile_csv.path),
            (out.manifest.uri, out.manifest.path),
        ],
    })
}

/// Tessellates the open part and studies it under the given supports and loads:
/// `fix=side` holds a side of the bounding box, `side=fx:fy:fz` spreads a force
/// in newtons over one, and `cells=n` sets the mesh cells along the longest axis.
pub(super) fn prepare_cad_fem(
    app: &DesktopStudioApp,
    name: &str,
    material: &str,
    args: &[&str],
) -> Result<LiveRun, String> {
    use fem::voxel_mesh::VoxelResolution;

    const DEFAULT_CELLS: usize = 16;

    fn side(name: &str) -> Result<Region, String> {
        Ok(Region::Side(match name {
            "x_min" => BoxSide::XMin,
            "x_max" => BoxSide::XMax,
            "y_min" => BoxSide::YMin,
            "y_max" => BoxSide::YMax,
            "z_min" => BoxSide::ZMin,
            "z_max" => BoxSide::ZMax,
            _ => {
                return Err(format!(
                    "bad side '{name}' (expected x_min|x_max|y_min|y_max|z_min|z_max)"
                ));
            }
        }))
    }

    let name = run_name(name)?;
    let material = match material {
        "steel" => StructuralMaterialSpec::steel_1018(),
        "aluminum" => StructuralMaterialSpec::aluminum_6061(),
        "titanium" => StructuralMaterialSpec::titanium_ti6al4v(),
        _ => {
            return Err(format!(
                "bad material '{material}' (expected steel|aluminum|titanium)"
            ));
        }
    };
    let mut spec = CadSolidFemSpec {
        name: name.clone(),
        resolution: VoxelResolution::CellsAlongLongestAxis(DEFAULT_CELLS),
        material_name: material.name,
        youngs_pa: material.youngs_pa,
        poisson: material.poisson,
        supports: Vec::new(),
        loads: Vec::new(),
    };
    let mut cells = None;
    for arg in args {
        let (key, value) = arg.split_once('=').ok_or_else(|| {
            format!("bad argument '{arg}' (expected fix=side, side=fx:fy:fz or cells=n)")
        })?;
        match key {
            "fix" => spec
                .supports
                .push(Support::clamp(format!("fix_{value}"), side(value)?)),
            "cells" => {
                let count = parse_count(Some(&value), "cells", DEFAULT_CELLS)?;
                if cells.replace(count).is_some() {
                    return Err("'cells' is given twice".to_owned());
                }
                spec.resolution = VoxelResolution::CellsAlongLongestAxis(count);
            }
            _ => {
                let region = side(key)?;
                let force = value
                    .split(':')
                    .map(|axis| parse_f64(axis, "force"))
                    .collect::<Result<Vec<_>, _>>()?;
                let force_n = force
                    .try_into()
                    .map_err(|_| format!("bad force '{value}' (expected fx:fy:fz in newtons)"))?;
                spec.loads.push(Load {
                    name: format!("load_{key}"),
                    region,
                    force_n,
                });
            }
        }
    }
    spec.validate().map_err(|e| e.to_string())?;

    let part = app.active_cad_part().ok_or("no CAD part is open")?;
    let surface = tessellate_open_part(&OpenCadPart {
        part_id: part.part_id(),
        session: part.as_live().map(CadWorkspace::occt_session),
        lin_deflection_mm: part.tess_lin_deflection_mm(),
        ang_deflection_rad: part.tess_ang_deflection_rad(),
    })
    .map_err(|e| e.to_string())?;

    let bridge = move |ctx: &BridgeJobContext<'_>, dir: &Path, db: &mut AssetDb| {
        ctx.live_step(0.1, "meshing and solving the CAD part")?;
        let out = run_cad_surface_fem(&surface, &spec, dir, db).map_err(|e| e.to_string())?;
        ctx.live_step(0.8, "collecting CAD FEM results")?;
        let solution = &out.solution;
        Ok(LiveOutput {
            // The peak stress of a voxel mesh is approximate, so the key says so.
            reply: format!(
                "report={};mesh={};tets={};max_displacement_mm={:.6};approx_peak_mpa={:.3};volume_error={:.4}",
                out.report.uri,
                out.result_mesh.uri,
                solution.mesh.tets.len(),
                solution.max_displacement_m * 1e3,
                solution.peak_von_mises_pa / 1e6,
                solution.voxel.relative_volume_error
            ),
            status: approximate_fem_status(&format!(
                "Live CAD FEM {}: {} tets, {:.4} mm",
                spec.name,
                solution.mesh.tets.len(),
                solution.max_displacement_m * 1e3
            )),
            files: vec![
                (out.report.uri, out.report.path),
                (out.result_mesh.uri, out.result_mesh.path),
            ],
        })
    };
    Ok(LiveRun {
        area: "cad",
        name,
        bridge: Box::new(bridge),
    })
}

impl DesktopStudioApp {
    /// Runs `sim_live_case` on the open Sim Analysis case/document, matching
    /// the Sim Studio UI solve (`check_mesh = false`) or 2x mesh check
    /// (`check_mesh = true`).
    pub fn run_sim_live_case(&mut self, name: &str, check_mesh: bool) -> Result<String, String> {
        let option = check_mesh.then_some("check_mesh");
        let run = prepare_sim_case(self, name, option.as_ref())?;
        self.run_live(run)
    }
}
