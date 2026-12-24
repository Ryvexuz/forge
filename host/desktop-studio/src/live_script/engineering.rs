//! Live board thermal, Sim case and CAD surface studies.

use std::path::Path;

use asset_db::AssetDb;
use parametric_cad::model::PartDocument;
use parametric_cad::occt::evaluate_document_occt;
use parametric_cad::settings::ParametricConfig;

use super::{LiveOutput, LiveRun, run_name};
use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::cad_fem_bridge::StructuralMaterialSpec;
use crate::cad_workspace::ActiveCadPart;
use crate::eda_cad_thermal_bridge::{self, BoardSource, EdaThermalBridgeSpec};
use crate::iw6_script::{parse_count, parse_f64};
use crate::live_adapters::cad_solid::{
    BoxSide, CadFemStage, CadSolidFemReport, CadSolidFemSpec, CadSurface, Load, Region, Support,
    no_live_solid, run_cad_surface_fem_with_progress, tessellate_evaluation,
};
use crate::live_adapters::eda_thermal::{
    ComponentThermalInput, EdaThermalAdapterConfig, eda_thermal_spec_from_document,
};
use crate::live_adapters::sim_case::{self, SimCaseSpec};
use crate::providers::simulation::MeshComparison;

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
    let source = BoardSource {
        revision_sha256: board.revision_sha256()?,
        default_zero_amp_nets: config.default_zero_amp_nets(&spec),
    };
    Ok(LiveRun {
        area: "eda",
        name,
        bridge: Box::new(move |ctx, dir, db| {
            run_eda_thermal(ctx, &spec, &source, dir.begin()?, db)
        }),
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
    source: &BoardSource,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "solving board temperatures")?;
    let out = eda_cad_thermal_bridge::run_board_thermal(spec, dir, db, Some(source))
        .map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting thermal results")?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    let verdict = |passed| if passed { "pass" } else { "fail" };
    let health = verdict(out.passed);
    let defaults = source.default_zero_amp_nets.len();
    let current = if defaults > 0 {
        "0A assumed"
    } else {
        "A/segment"
    };
    let temps_ok = out.thermal.components.iter().all(|c| !c.over_limit);
    let ampacity_ok =
        out.ampacity_violations.is_empty() && out.trace_ampacity.iter().all(|t| t.within_rating);
    let clearance_ok = out.enclosure_findings.is_empty();
    Ok(LiveOutput {
        reply: format!(
            "manifest={};heatmap={};passed={};max_c={:.3};power_w={:.3};source=authored_board;board_sha256={};drc_passed={};ampacity_passed={ampacity_ok};enclosure_passed={clearance_ok};temperatures_passed={temps_ok};thermal_model=2d_steady;current_model=full_net_per_segment;defaulted_currents={defaults};via_count={};via_heat_flow=ignored",
            uri("manifest"),
            uri("heatmap"),
            out.passed,
            out.thermal.max_c,
            out.thermal.total_power_w,
            source.revision_sha256,
            out.drc.passed,
            spec.vias.len(),
        ),
        status: format!(
            "Live EDA thermal {}: PCB 2D C | {current} | no via heat | {health} — max {:.1} C, {:.3} W, DRC {}, ampacity {}, enclosure {}, temperatures {}, {defaults} net(s) default to 0 A, full current on each segment, {} via(s) excluded from heating, overall {health}",
            out.name,
            out.thermal.max_c,
            out.thermal.total_power_w,
            verdict(out.drc.passed),
            verdict(ampacity_ok),
            verdict(clearance_ok),
            verdict(temps_ok),
            spec.vias.len(),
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
        bridge: Box::new(move |ctx, dir, db| run_sim_case_live(ctx, &spec, dir.begin()?, db)),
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
    let refined = out.solution.refinement.as_ref();
    let convergence = MeshComparison::status(refined);
    let comparison = match refined {
        None => "no check",
        Some(c) if c.converged => "2x agrees",
        Some(_) => "2x differs",
    };
    let refined_metrics = refined.map_or_else(String::new, |c| {
        format!(
            ";refined_max_deflection_mm={:.6};refined_peak_mpa={:.3}",
            c.max_y_m * 1e3,
            c.peak_pa / 1e6
        )
    });
    Ok(LiveOutput {
        reply: format!(
            "manifest={};solution={};profile={};case={};tets={};dofs={};max_deflection_mm={:.6};max_stress_mpa={:.3};check_mesh={};converged={};source=sim_beam;result_mesh=base;mesh_convergence_status={convergence};stress_verified=false;safety_factor_verified=false{refined_metrics}",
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
            "Live Sim {}: Beam base mm/MPa SF unverified {comparison} — {} ({} tets, d={:.2}mm, preview peak={:.1}MPa), mesh {convergence}, stress and safety factor unverified",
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

/// Only the committed feature tree and its evaluation settings are needed.
/// The live OCCT handles, triangulation caches and undo history stay on the
/// owning thread. Capturing these values requires no OCCT evaluation.
struct CadSnapshot {
    part_id: String,
    document: PartDocument,
    config: ParametricConfig,
    lin_deflection_mm: f64,
    ang_deflection_rad: f64,
}

impl CadSnapshot {
    fn capture(part: &ActiveCadPart) -> Result<Self, String> {
        let workspace = part
            .as_live()
            .ok_or_else(|| no_live_solid(part.part_id()).to_string())?;
        let session = workspace.occt_session();
        if session.final_shape().is_none() {
            return Err(format!(
                "cannot tessellate the CAD part: `{}`: geometry error: no active solid in OCCT part evaluation",
                part.part_id()
            ));
        }
        Ok(Self {
            part_id: part.part_id().to_owned(),
            document: session.document().clone(),
            config: session.config().clone(),
            lin_deflection_mm: part.tess_lin_deflection_mm(),
            ang_deflection_rad: part.tess_ang_deflection_rad(),
        })
    }

    /// Build, mesh and drop a fresh set of native handles on this worker.
    /// OCCT regeneration and triangulation can only be stopped between calls.
    fn tessellate(
        self,
        step: &impl Fn(f32, &'static str) -> Result<(), String>,
    ) -> Result<CadSurface, String> {
        step(0.04, "regenerating the CAD solid")?;
        let eval = evaluate_document_occt(&self.document, &self.config)
            .map_err(|e| format!("cannot regenerate CAD part `{}`: {e}", self.part_id))?;
        step(0.14, "tessellating the CAD solid")?;
        tessellate_evaluation(
            &self.part_id,
            self.document.revision,
            &eval,
            self.lin_deflection_mm,
            self.ang_deflection_rad,
        )
        .map_err(|e| e.to_string())
    }

    fn run<'a>(
        self,
        spec: &CadSolidFemSpec,
        begin_write: impl FnOnce() -> Result<&'a Path, String>,
        db: &mut AssetDb,
        step: impl Fn(f32, &'static str) -> Result<(), String>,
    ) -> Result<CadSolidFemReport, String> {
        let surface = self.tessellate(&step)?;
        let begin = |stage| {
            let (progress, summary) = match stage {
                CadFemStage::Mesh => (0.25, "meshing the CAD surface"),
                CadFemStage::Supports => (0.35, "applying CAD supports"),
                CadFemStage::Loads => (0.40, "applying CAD loads"),
                CadFemStage::Solve => (0.45, "solving CAD elasticity"),
                CadFemStage::Results => (0.70, "checking CAD reactions and stress"),
                CadFemStage::Write => (0.77, "staging CAD FEM files"),
            };
            step(progress, summary).is_ok()
        };
        run_cad_surface_fem_with_progress(&surface, spec, begin_write()?, db, Some(&begin))
            .map_err(|e| e.to_string())
    }
}

/// Studies the open part under the given supports and loads:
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
    let snapshot = CadSnapshot::capture(part)?;

    let bridge = move |ctx: &BridgeJobContext<'_>,
                       dir: super::BridgeTarget<'_>,
                       db: &mut AssetDb| {
        let out = snapshot.run(
            &spec,
            || dir.begin(),
            db,
            |progress, label| ctx.live_step(progress, label),
        )?;
        ctx.live_step(0.8, "collecting CAD FEM results")?;
        let solution = &out.solution;
        Ok(LiveOutput {
            // The peak stress of a voxel mesh is approximate, so the key says so.
            reply: format!(
                "report={};mesh={};tets={};max_displacement_mm={:.6};approx_peak_mpa={:.3};volume_error={:.4};source=open_cad_part;mesh_kind=voxel;stress_verified=false;safety_factor=unavailable",
                out.report.uri,
                out.result_mesh.uri,
                solution.mesh.tets.len(),
                solution.max_displacement_m * 1e3,
                solution.peak_von_mises_pa / 1e6,
                solution.voxel.relative_volume_error
            ),
            status: format!(
                "approximate FEM {}: Part voxel mm | peak MPa estimate — {} tets, {:.4} mm, {:.3} MPa on a stepped boundary, no safety factor",
                spec.name,
                solution.mesh.tets.len(),
                solution.max_displacement_m * 1e3,
                solution.peak_von_mises_pa / 1e6
            ),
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

#[cfg(test)]
mod analysis_worker {
    use super::*;
    use crate::background_jobs::BackgroundComputePool;
    use crate::bridge_jobs::{BridgeJob, BridgeJobError};
    use crate::cad_workspace::CadWorkspace;
    use crate::live_adapters::cad_solid::{
        OpenCadPart, run_open_cad_part_fem, tessellate_open_part,
    };
    use fem::voxel_mesh::VoxelResolution;
    use parametric_cad::occt::{FLANGE_EXTRUDE_ID, FlangedBracketParams};
    use std::{
        cell::RefCell,
        fs,
        path::PathBuf,
        sync::mpsc::channel,
        thread,
        time::{Duration, Instant},
    };

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            Self(crate::scratch::create_dir(
                std::env::temp_dir(),
                "analysis-worker",
            ))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn edited() -> CadWorkspace {
        let mut part = CadWorkspace::flanged_bracket("edited", FlangedBracketParams::default())
            .expect("live OCCT bracket");
        part.edit_dimension(FLANGE_EXTRUDE_ID, "flange_t", 15.0)
            .unwrap();
        part.set_tessellation_deflection(0.08, 0.3).unwrap();
        part
    }

    fn study() -> CadSolidFemSpec {
        let steel = StructuralMaterialSpec::steel_1018();
        CadSolidFemSpec {
            name: "bracket".into(),
            resolution: VoxelResolution::CellsAlongLongestAxis(10),
            material_name: steel.name,
            youngs_pa: steel.youngs_pa,
            poisson: steel.poisson,
            supports: vec![Support::clamp("fix_z_min", Region::Side(BoxSide::ZMin))],
            loads: vec![Load {
                name: "load_z_max".into(),
                region: Region::Side(BoxSide::ZMax),
                force_n: [0., 0., -200.],
            }],
        }
    }

    #[test]
    fn worker_rebuild_matches_the_edited_owner_surface_and_direct_solve_byte_for_byte() {
        let dir = Scratch::new();
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.set_cad_workspace(edited());
        app.save_project_as(&dir.0.join("part.bssession")).unwrap();
        let part = app.cad_workspace().unwrap();
        let owner = OpenCadPart {
            part_id: part.part_id(),
            session: Some(part.occt_session()),
            lin_deflection_mm: part.tess_lin_deflection_mm(),
            ang_deflection_rad: part.tess_ang_deflection_rad(),
        };
        let expected = tessellate_open_part(&owner).unwrap();
        let direct =
            run_open_cad_part_fem(&owner, &study(), &dir.0.join("direct"), &mut AssetDb::new())
                .unwrap();
        let start = Instant::now();
        let snapshot = CadSnapshot::capture(app.active_cad_part().unwrap()).unwrap();
        eprintln!("CAD value snapshot {:?}", start.elapsed());
        let rebuilt = thread::spawn(move || snapshot.tessellate(&|_, _| Ok(())))
            .join()
            .unwrap()
            .unwrap();
        assert_eq!(expected, rebuilt);

        let start = Instant::now();
        let run = prepare_cad_fem(
            &app,
            "bracket",
            "steel",
            &["fix=z_min", "z_max=0:0:-200", "cells=10"],
        )
        .unwrap();
        let queued = app
            .with_background_live_runs("cad_live_fem", |app| app.run_live(run))
            .unwrap();
        eprintln!("CAD owner preparation and queue {:?}", start.elapsed());
        let id = queued.strip_prefix("job=").unwrap().parse().unwrap();
        let compute = Instant::now();
        let info = app.bg_pool.take_job(id).unwrap().wait();
        eprintln!("CAD worker wait {:?}", compute.elapsed());
        assert!(info.succeeded, "{info:?}");
        assert!(app.artifact_index().unwrap().is_empty());
        let publish = Instant::now();
        app.drain_completions();
        eprintln!("CAD owner publication {:?}", publish.elapsed());
        let index = app.artifact_index().unwrap();
        assert_eq!(index.len(), 2, "{}", app.mode_status);
        for artifact in [direct.report, direct.result_mesh] {
            let published = index.by_uri(&artifact.uri).unwrap();
            assert_eq!(published.sha256(), artifact.sha256);
            let bytes = fs::read(&artifact.path).unwrap();
            assert!(fs::read(dir.0.join(published.path())).unwrap() == bytes);
            assert!(
                app.workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(&artifact.uri)
                    .unwrap()
                    .payload
                    .as_slice()
                    == bytes.as_slice()
            );
        }
    }

    #[test]
    fn cancelling_at_each_analysis_boundary_stops_before_the_next_phase_or_file() {
        const TIMEOUT: Duration = Duration::from_secs(120);
        let phases = [
            "regenerating the CAD solid",
            "tessellating the CAD solid",
            "meshing the CAD surface",
            "applying CAD supports",
            "applying CAD loads",
            "solving CAD elasticity",
            "checking CAD reactions and stress",
            "staging CAD FEM files",
        ];
        let part = ActiveCadPart::live(edited());
        let mut pool = BackgroundComputePool::with_max_concurrent(1);
        let mut db = AssetDb::new();
        for (index, until) in phases.iter().copied().enumerate() {
            // Pause at a real phase boundary instead of racing a fast solver.
            // Use the live cancellation token and inspect the private DB before
            // BridgeJob has a chance to discard a result.
            let dir = Scratch::new();
            let path = dir.0.clone();
            let owner = thread::current().id();
            let input = CadSnapshot::capture(&part).unwrap();
            let (reached, signal) = channel();
            let (resume, wait) = channel();
            let (finished, evidence) = channel();
            let job = BridgeJob::spawn_with_context(&mut pool, "cad", move |ctx, worker_db| {
                let seen = RefCell::new(Vec::new());
                let result = input.run(
                    &study(),
                    || Ok(path.as_path()),
                    worker_db,
                    |progress, label| {
                        seen.borrow_mut().push((progress, label));
                        if label == until {
                            reached.send(thread::current().id()).unwrap();
                            wait.recv_timeout(TIMEOUT).unwrap();
                        }
                        ctx.live_step(progress, label)
                    },
                );
                finished
                    .send((
                        seen.into_inner(),
                        result.as_ref().err().cloned(),
                        worker_db.asset_count(),
                    ))
                    .unwrap();
                result.map(drop)
            })
            .unwrap();
            assert_ne!(signal.recv_timeout(TIMEOUT).unwrap(), owner);
            assert!(job.cancel_in_pool(&pool));
            resume.send(()).unwrap();
            let (seen, error, assets) = evidence.recv_timeout(TIMEOUT).unwrap();
            assert_eq!(error.as_deref(), Some("cancelled"));
            assert_eq!(assets, 0);
            assert!(seen.windows(2).all(|p| p[0].0 < p[1].0));
            assert_eq!(
                seen.iter().map(|p| p.1).collect::<Vec<_>>(),
                phases[..=index]
            );
            assert!(matches!(
                job.wait_and_commit(&mut db),
                Err(BridgeJobError::Cancelled)
            ));
            assert_eq!(db.asset_count(), 0);
            assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 0, "{until}");
        }
    }
}
