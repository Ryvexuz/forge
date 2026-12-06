use std::f64::consts::PI;
use std::path::PathBuf;
use std::process::Command;

use brep_kernel::brep::{Axis, EdgePredicate, FacePredicate, SurfaceGeom, TopoRole};
use brep_kernel::config::{
    BrepConfig, create_exclusive_run_dir, discover_broadsword_root, open_safe_under_root,
};
use brep_kernel::error::CadError;
use brep_kernel::fillet::fillet_edge;
use brep_kernel::fixtures::{
    MetricReport, fnv1a_64, read_fixture_utf8, verify_fixture_inventory,
};
use brep_kernel::math::dist3;
use brep_kernel::step::{export_step_solid, import_step_solid};

fn main() {
    if let Err(err) = run() {
        eprintln!("cad_acceptance failed: {err}");
        std::process::exit(1);
    }
}

struct CliArgs {
    run_id: String,
}

fn parse_args() -> Result<CliArgs, CadError> {
    let mut produce = false;
    let mut run_id: Option<String> = None;
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--produce" => {
                if produce {
                    return Err(CadError::invalid_input("cli", "duplicate `--produce` flag"));
                }
                produce = true;
            }
            "--run-id" => {
                if run_id.is_some() {
                    return Err(CadError::invalid_input("cli", "duplicate `--run-id` flag"));
                }
                let val = args.next().ok_or_else(|| {
                    CadError::invalid_input("cli", "`--run-id` requires a value")
                })?;
                run_id = Some(val);
            }
            other => {
                return Err(CadError::invalid_input(
                    "cli",
                    format!("unknown argument `{other}`; usage: cad_acceptance --produce [--run-id <id>]"),
                ));
            }
        }
    }

    if !produce {
        return Err(CadError::invalid_input(
            "cli",
            "missing required `--produce` flag",
        ));
    }

    Ok(CliArgs {
        run_id: run_id.unwrap_or_else(|| format!("run_{}", std::process::id())),
    })
}

fn run() -> Result<(), CadError> {
    let cli = parse_args()?;
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = BrepConfig::load_from_crate_dir(&crate_dir)?;
    let discovered = discover_broadsword_root(&crate_dir, config.max_root_search_levels)?;

    // 1. Load & verify fixtures dynamically via provenance.txt
    let fixture_dir = config.resolve_fixture_dir(&crate_dir)?;
    let inventory = verify_fixture_inventory(&fixture_dir, &config)?;
    let box_prov = inventory
        .provenance
        .iter()
        .find(|p| p.file == "box-mm.step" || p.case_id == "box-mm")
        .ok_or_else(|| {
            CadError::incomplete_artifact("missing `box-mm` entry in provenance.txt")
        })?;
    let box_step_text = read_fixture_utf8(&fixture_dir, &box_prov.file, config.max_input_bytes)?;
    let input_hash = fnv1a_64(box_step_text.as_bytes());
    let input_bytes = box_step_text.len();

    // 2. Create exclusive run directory (fail closed if already exists)
    let mut writer = create_exclusive_run_dir(
        &discovered.scratch_dir,
        &config.artifact_subdir,
        &cli.run_id,
        config.max_output_bytes,
    )?;

    // 3. Import box-mm.step & verify pre-fillet analytic properties
    let pre_import = import_step_solid(&box_step_text, &config)?;
    if pre_import.root_count != 1 {
        return Err(CadError::topology(format!(
            "expected root_count=1, got {}",
            pre_import.root_count
        )));
    }
    if pre_import.unit_name != "mm" {
        return Err(CadError::unsupported_format(format!(
            "expected mm unit, got {}",
            pre_import.unit_name
        )));
    }

    let a = config.primary_box_a_mm;
    let b = config.primary_box_b_mm;
    let l = config.primary_box_l_mm;
    let r = config.primary_fillet_radius_mm;

    let pre_bounds = pre_import.solid.bounds()?;
    if dist3(pre_bounds.min, [0.0, 0.0, 0.0]) > config.length_tol_mm
        || dist3(pre_bounds.max, [a, b, l]) > config.length_tol_mm
    {
        return Err(CadError::out_of_band(
            "pre_bounds",
            format!("unexpected bounds {:?}..{:?}", pre_bounds.min, pre_bounds.max),
        ));
    }

    let pre_mp = pre_import.solid.mass_properties()?;
    let ref_pre_vol = a * b * l;
    MetricReport {
        case_id: "box-mm".to_string(),
        metric_name: "pre_volume_mm3".to_string(),
        measured: pre_mp.volume_mm3,
        reference: ref_pre_vol,
        abs_tol: config.volume_abs_tol_mm3,
        rel_tol: config.volume_rel_tol,
    }
    .check()?;

    // 4. Select convex edge at x=a, y=b, z in [0, L] and fillet with r
    let edge_handle = pre_import
        .solid
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: a,
            coord_b: b,
            tol: config.length_tol_mm,
        })?;
    let filleted = fillet_edge(&pre_import.solid, edge_handle, r, &config)?;
    let post_mp = filleted.mass_properties()?;
    let ref_post_vol = a * b * l - (1.0 - PI / 4.0) * r * r * l;
    MetricReport {
        case_id: "box-mm-fillet".to_string(),
        metric_name: "post_volume_mm3".to_string(),
        measured: post_mp.volume_mm3,
        reference: ref_post_vol,
        abs_tol: config.volume_abs_tol_mm3,
        rel_tol: config.volume_rel_tol,
    }
    .check()?;

    let fillet_face = filleted.select_face(&FacePredicate::SemanticTagMatch {
        feature_id: 0,
        role: TopoRole::FilletCyl(0),
        local_id: 0,
    })?;
    let witnesses = filleted.tangency_witnesses_for_face(fillet_face)?;
    let max_normal_diff = witnesses
        .iter()
        .map(|w| w.normal_diff)
        .fold(0.0_f64, f64::max);
    if max_normal_diff > config.normal_tol {
        return Err(CadError::fillet(format!(
            "max_normal_diff={max_normal_diff} > normal_tol={}",
            config.normal_tol
        )));
    }

    // 5. Export input and filleted STEP artifacts exclusively inside run_dir
    let filleted_step = export_step_solid(&filleted, &config)?;
    let output_hash = fnv1a_64(filleted_step.as_bytes());
    let output_bytes = filleted_step.len();

    writer.write_exclusive_file("input_box.step", box_step_text.as_bytes())?;
    let out_step_path = writer.write_exclusive_file("filleted_box.step", filleted_step.as_bytes())?;

    // 6. Fresh-context re-read and verification from disk
    let mut disk_file = open_safe_under_root(writer.run_dir(), "filleted_box.step")?;
    let mut disk_text = String::new();
    std::io::Read::read_to_string(&mut disk_file, &mut disk_text)
        .map_err(|e| CadError::io(out_step_path.display().to_string(), e))?;
    drop(disk_file);

    let reimport = import_step_solid(&disk_text, &config)?;
    if !reimport
        .schema
        .to_ascii_uppercase()
        .starts_with(&config.approved_schema)
    {
        return Err(CadError::unsupported_format(format!(
            "reimported schema `{}` mismatch",
            reimport.schema
        )));
    }
    if reimport.unit_name != "mm" {
        return Err(CadError::unsupported_format(format!(
            "reimported unit `{}` != mm",
            reimport.unit_name
        )));
    }
    let re_counts = reimport.solid.surface_type_counts();
    if re_counts.cylindrical != 1 {
        return Err(CadError::topology(format!(
            "expected 1 cylindrical face after reimport, got {}",
            re_counts.cylindrical
        )));
    }
    let re_cyl_face = reimport
        .solid
        .faces()
        .iter()
        .find(|f| matches!(f.surface, SurfaceGeom::Cylinder { .. }))
        .ok_or_else(|| CadError::topology("missing cylindrical fillet face after reimport"))?;
    if let SurfaceGeom::Cylinder { radius, .. } = re_cyl_face.surface
        && (radius - r).abs() > config.length_tol_mm
    {
        return Err(CadError::out_of_band(
            "reimported_radius",
            format!("radius {radius} != expected {r}"),
        ));
    }
    let re_witnesses = reimport
        .solid
        .tangency_witnesses_for_face(reimport.solid.face_handle(re_cyl_face.id))?;
    let re_max_normal_diff = re_witnesses
        .iter()
        .map(|w| w.normal_diff)
        .fold(0.0_f64, f64::max);
    if re_max_normal_diff > config.normal_tol {
        return Err(CadError::fillet(format!(
            "reimported max_normal_diff={re_max_normal_diff} > normal_tol={}",
            config.normal_tol
        )));
    }
    let re_bounds = reimport.solid.bounds()?;
    if dist3(re_bounds.min, [0.0, 0.0, 0.0]) > config.length_tol_mm
        || dist3(re_bounds.max, [a, b, l]) > config.length_tol_mm
    {
        return Err(CadError::out_of_band(
            "reimported_bounds",
            format!("bounds mismatch {:?}..{:?}", re_bounds.min, re_bounds.max),
        ));
    }
    let re_mp = reimport.solid.mass_properties()?;
    MetricReport {
        case_id: "box-mm-fillet-reimport".to_string(),
        metric_name: "reimport_volume_mm3".to_string(),
        measured: re_mp.volume_mm3,
        reference: ref_post_vol,
        abs_tol: config.volume_abs_tol_mm3,
        rel_tol: config.volume_rel_tol,
    }
    .check()?;

    // 7. Publish manifest.toml LAST
    let git_rev = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(&crate_dir)
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
            } else {
                None
            }
        })
        .unwrap_or_else(|| "unknown".to_string());

    let mut manifest = String::new();
    manifest.push_str("schema = 1\n");
    manifest.push_str(&format!("run_id = \"{}\"\n", cli.run_id));
    manifest.push_str(&format!("git_revision = \"{git_rev}\"\n"));
    manifest.push_str(&format!(
        "fixture_path = \"{}/{}\"\n",
        config.fixture_dir, box_prov.file
    ));
    manifest.push_str("output_path = \"filleted_box.step\"\n");
    manifest.push_str(&format!("input_bytes = {input_bytes}\n"));
    manifest.push_str(&format!("input_fnv1a_64 = \"{input_hash:#018x}\"\n"));
    manifest.push_str(&format!("output_bytes = {output_bytes}\n"));
    manifest.push_str(&format!("output_fnv1a_64 = \"{output_hash:#018x}\"\n"));
    manifest.push_str(&format!("pre_volume_mm3 = \"{:.12}\"\n", pre_mp.volume_mm3));
    manifest.push_str(&format!("post_volume_mm3 = \"{:.12}\"\n", re_mp.volume_mm3));
    manifest.push_str(&format!("fillet_radius_mm = \"{r:.6}\"\n"));
    manifest.push_str(&format!("max_normal_diff = \"{re_max_normal_diff:.6e}\"\n"));
    manifest.push_str(&format!("approved_schema = \"{}\"\n", config.approved_schema));
    manifest.push_str(&format!("canonical_unit = \"{}\"\n", config.canonical_unit));

    let manifest_path = writer.publish_manifest_last(&manifest)?;

    println!("run_id={}", cli.run_id);
    println!("manifest_path={}", manifest_path.display());
    println!("pre_volume_mm3={:.9}", pre_mp.volume_mm3);
    println!("post_volume_mm3={:.9}", re_mp.volume_mm3);
    println!("fillet_radius_mm={r:.6}");
    println!("max_normal_diff={re_max_normal_diff:.6e}");
    println!("cad-exchange: READY");
    Ok(())
}
