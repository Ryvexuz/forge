//! Prepare the MSH operation without opening the mesh on the owner thread.

use super::ScriptLine;
use crate::bridge_support::is_windows_reserved_name;
use crate::cad_fem_bridge::StructuralMaterialSpec;
use crate::iw6_script::{parse_f64, safe_name};
use crate::live_script::{LiveOutput, LiveRun};
use crate::msh_study::{self, BoxSide, LengthUnit, Load, MshStudySpec, Region, Support};

/// The elastic study of a `.msh` file. The mesh is read on the worker.
pub(super) fn prepare_msh_study(line: &ScriptLine<'_>) -> Result<LiveRun, String> {
    let [_, name, path, material, args @ ..] = line.tokens else {
        return Err(line.usage());
    };
    let name = safe_name(name, "name")?;
    if name.starts_with('-') || is_windows_reserved_name(name) {
        return Err(format!(
            "bad name '{name}' (reserved, or starts with a dash)"
        ));
    }
    let material = match *material {
        "steel" => StructuralMaterialSpec::steel_1018(),
        "aluminum" => StructuralMaterialSpec::aluminum_6061(),
        "titanium" => StructuralMaterialSpec::titanium_ti6al4v(),
        _ => {
            return Err(format!(
                "bad material '{material}' (expected steel|aluminum|titanium)"
            ));
        }
    };
    let side = |text: &str| {
        BoxSide::parse(text)
            .map(Region::Side)
            .map_err(|e| e.to_string())
    };
    let mut unit = None;
    let (mut supports, mut loads) = (Vec::new(), Vec::new());
    for arg in args {
        let (key, value) = arg.split_once('=').ok_or_else(|| {
            format!("bad argument '{arg}' (expected unit=mm, fix=side or side=fx:fy:fz)")
        })?;
        match key {
            "unit" => {
                let parsed = LengthUnit::parse(value).map_err(|e| e.to_string())?;
                if unit.replace(parsed).is_some() {
                    return Err("'unit' is given twice".into());
                }
            }
            "fix" => supports.push(Support::clamp(format!("fix_{value}"), side(value)?)),
            _ => {
                let force = value
                    .split(':')
                    .map(|axis| parse_f64(axis, "force"))
                    .collect::<Result<Vec<_>, _>>()?;
                loads.push(Load {
                    name: format!("load_{key}"),
                    region: side(key)?,
                    force_n: force.try_into().map_err(|_| {
                        format!("bad force '{value}' (expected fx:fy:fz in newtons)")
                    })?,
                });
            }
        }
    }
    let spec = MshStudySpec {
        name: name.to_owned(),
        // Guessing here would scale every result.
        length_unit: unit.ok_or("a .msh file has no length unit: add unit=m or unit=mm")?,
        reorient_inverted: true,
        material_name: material.name,
        youngs_pa: material.youngs_pa,
        poisson: material.poisson,
        supports,
        loads,
    };
    spec.validate().map_err(|e| e.to_string())?;
    let path = std::path::absolute(path).map_err(|e| format!("bad mesh path '{path}': {e}"))?;
    let selection = line.selected_mesh.cloned();
    if selection.as_ref().is_some_and(|input| input.path != path) {
        return Err("the selected MSH path changed. Choose the mesh again".into());
    }
    if !path.is_file() {
        return Err(format!("No MSH file at {}", path.display()));
    }
    Ok(LiveRun {
        area: "msh",
        name: name.to_owned(),
        bridge: Box::new(move |ctx, dir, db| {
            ctx.live_step(0.1, "loading and solving the MSH study")?;
            let (out, source_sha256) = msh_study::run_selected_msh_study(
                &path,
                &spec,
                selection.as_ref(),
                dir.begin()?,
                db,
            )
            .map_err(|e| e.to_string())?;
            ctx.live_step(0.8, "collecting MSH results")?;
            let solution = &out.solution;
            Ok(LiveOutput {
                reply: format!(
                    "mesh_warning={};source_sha256={source_sha256};input_length_unit={};\
                     topology=tet4;dofs={};max_dofs={};report={};mesh={};tets={};\
                     max_displacement_mm={:.6};peak_mpa={:.3}",
                    msh_study::STRESS_WARNING,
                    solution.input_length_unit,
                    3 * solution.mesh.nodes.len(),
                    msh_study::MAX_DOFS,
                    out.report.uri,
                    out.result_mesh.uri,
                    solution.mesh.tets.len(),
                    solution.max_displacement_m * 1e3,
                    solution.peak_von_mises_pa / 1e6
                ),
                status: out.status,
                files: vec![
                    (out.report.uri, out.report.path),
                    (out.result_mesh.uri, out.result_mesh.path),
                ],
            })
        }),
    })
}
