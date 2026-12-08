use std::path::PathBuf;

use assemblies_drawings::assembly::{
    Assembly, CoincidentAlignment, DistanceMode, LocalDatum, Mate, MateId, MateKind, PartId,
    PartShape, RigidPart,
};
use assemblies_drawings::config::{
    AsmConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
use assemblies_drawings::drawing::{ViewKind, generate_orthographic_drawing};
use assemblies_drawings::dxf::{export_dxf_r12, verify_dxf_round_trip};
use assemblies_drawings::error::AsmError;
use assemblies_drawings::math::Se3;
use assemblies_drawings::solver::{SolverOptions, solve_assembly};

fn main() {
    if let Err(err) = run() {
        eprintln!("asm_dxf_check failed: {err}");
        std::process::exit(1);
    }
}

fn build_10_part_assembly() -> Result<Assembly, AsmError> {
    let mut asm = Assembly::new();

    // 1. BasePlate (grounded)
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "BasePlate".to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [120.0, 80.0, 10.0],
        },
    })?;

    // 2. LeftRail
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "LeftRail".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([0.3, 0.7, 0.6], 0.15, [12.0, 7.0, 14.0])?,
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [100.0, 12.0, 12.0],
        },
    })?;

    // 3. RightRail
    asm.add_part(RigidPart {
        id: PartId(3),
        name: "RightRail".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([1.0, 1.0, 0.0], -0.2, [14.0, 54.0, 15.0])?,
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [100.0, 12.0, 12.0],
        },
    })?;

    // 4. Carriage
    asm.add_part(RigidPart {
        id: PartId(4),
        name: "Carriage".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([0.0, 1.0, 0.2], 0.18, [32.0, 15.0, 26.0])?,
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [24.0, 60.0, 14.0],
        },
    })?;

    // 5. PivotPin
    asm.add_part(RigidPart {
        id: PartId(5),
        name: "PivotPin".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([1.0, 0.2, 0.4], 0.25, [55.0, 44.0, 30.0])?,
        shape: PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: [0.0, 0.0, 1.0],
            radius: 5.0,
            length: 24.0,
        },
    })?;

    // 6. SwingArm
    asm.add_part(RigidPart {
        id: PartId(6),
        name: "SwingArm".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([0.1, 0.2, 1.0], 0.1, [58.0, 36.0, 50.0])?,
        shape: PartShape::Box {
            min: [-6.0, -6.0, 0.0],
            max: [44.0, 6.0, 8.0],
        },
    })?;

    // 7. EndBracket
    asm.add_part(RigidPart {
        id: PartId(7),
        name: "EndBracket".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([0.2, 1.0, 0.3], 0.15, [90.0, 13.0, 15.0])?,
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [14.0, 60.0, 26.0],
        },
    })?;

    // 8. DriveShaft
    asm.add_part(RigidPart {
        id: PartId(8),
        name: "DriveShaft".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([0.4, 0.3, 1.0], 0.15, [20.0, 38.0, 32.0])?,
        shape: PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: [1.0, 0.0, 0.0],
            radius: 4.0,
            length: 70.0,
        },
    })?;

    // 9. CollarA
    asm.add_part(RigidPart {
        id: PartId(9),
        name: "CollarA".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([1.0, 0.4, 0.2], -0.2, [34.0, 43.0, 25.0])?,
        shape: PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: [1.0, 0.0, 0.0],
            radius: 7.0,
            length: 10.0,
        },
    })?;

    // 10. CollarB
    asm.add_part(RigidPart {
        id: PartId(10),
        name: "CollarB".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([0.8, 0.2, -0.5], 0.2, [75.0, 37.0, 31.0])?,
        shape: PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: [1.0, 0.0, 0.0],
            radius: 7.0,
            length: 10.0,
        },
    })?;

    let mut next_mate_id = 1u64;
    let mut mate_id = || {
        let id = MateId(next_mate_id);
        next_mate_id += 1;
        id
    };

    // LeftRail (6 eqs): Coincident (3) + 3 PointToPoint (3)
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Coincident {
            datum_a: LocalDatum::new([10.0, 10.0, 10.0], [0.0, 0.0, 1.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, -1.0])?,
            alignment: CoincidentAlignment::Opposed,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 10.0, 10.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([10.0, 0.0, 10.0], [0.0, 1.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 1.0, 0.0])?,
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([110.0, 0.0, 10.0], [0.0, 1.0, 0.0])?,
            datum_b: LocalDatum::new([100.0, 0.0, 0.0], [0.0, 1.0, 0.0])?,
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;

    // RightRail (6 eqs): Slider with offset_mm = Some(48.0)
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(2),
        part_b: PartId(3),
        kind: MateKind::Slider {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0])?,
            offset_mm: Some(48.0),
        },
    })?;

    // Carriage (6 eqs): Slider(None) (5) + Distance PointToPoint (1)
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(2),
        part_b: PartId(4),
        kind: MateKind::Slider {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 12.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])?,
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])?,
            offset_mm: None,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(2),
        part_b: PartId(4),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 6.0, 12.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 6.0, 0.0], [1.0, 0.0, 0.0])?,
            distance_mm: 38.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;

    // PivotPin (6 eqs): Revolute(Some(0.0))
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(4),
        part_b: PartId(5),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::with_ref([12.0, 30.0, 14.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])?,
            angle_rad: Some(0.0),
        },
    })?;

    // SwingArm (6 eqs): Revolute(Some(0.5))
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(5),
        part_b: PartId(6),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 10.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])?,
            angle_rad: Some(0.5),
        },
    })?;

    // EndBracket (6 eqs): Distance PlaneOffset (3) + 3 PointToPoint (3)
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(7),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([96.0, 10.0, 0.0], [0.0, 0.0, 1.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0])?,
            distance_mm: 10.0,
            mode: DistanceMode::PlaneOffset,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(7),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([110.0, 10.0, 10.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            distance_mm: 14.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(7),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([96.0, 0.0, 10.0], [0.0, 1.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 1.0, 0.0])?,
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(7),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([96.0, 70.0, 10.0], [0.0, 1.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 60.0, 0.0], [0.0, 1.0, 0.0])?,
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;

    // DriveShaft (6 eqs): Revolute(None) (5) + PointToPoint (1)
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(7),
        part_b: PartId(8),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::new([0.0, 30.0, 18.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::new([70.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            angle_rad: None,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(7),
        part_b: PartId(8),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 40.0, 18.0], [0.0, 1.0, 0.0])?,
            datum_b: LocalDatum::new([70.0, 0.0, 10.0], [0.0, 0.0, 1.0])?,
            distance_mm: 200.0_f64.sqrt(),
            mode: DistanceMode::PointToPoint,
        },
    })?;

    // CollarA (6 eqs): Concentric (4) + 2 PointToPoint (2)
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(8),
        part_b: PartId(9),
        kind: MateKind::Concentric {
            datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(8),
        part_b: PartId(9),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            distance_mm: 5.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(9),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([31.0, 50.0, 28.0], [0.0, 1.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 10.0], [0.0, 0.0, 1.0])?,
            distance_mm: 200.0_f64.sqrt(),
            mode: DistanceMode::PointToPoint,
        },
    })?;

    // CollarB (6 eqs): Concentric (4) + 2 PointToPoint (2)
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(8),
        part_b: PartId(10),
        kind: MateKind::Concentric {
            datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(8),
        part_b: PartId(10),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0])?,
            distance_mm: 55.0,
            mode: DistanceMode::PointToPoint,
        },
    })?;
    asm.add_mate(Mate {
        id: mate_id(),
        part_a: PartId(1),
        part_b: PartId(10),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([81.0, 50.0, 28.0], [0.0, 1.0, 0.0])?,
            datum_b: LocalDatum::new([0.0, 0.0, 10.0], [0.0, 0.0, 1.0])?,
            distance_mm: 200.0_f64.sqrt(),
            mode: DistanceMode::PointToPoint,
        },
    })?;

    Ok(asm)
}

fn run() -> Result<(), AsmError> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = AsmConfig::load_from_crate_dir(&crate_dir)?;
    let scratch_root = discover_broadsword_scratch_dir(&crate_dir, cfg.max_root_search_levels)?;

    let asm = build_10_part_assembly()?;
    let options = SolverOptions {
        max_iterations: cfg.max_solver_iterations,
        residual_tol: cfg.residual_tol,
        rank_tol: cfg.rank_tol,
        initial_damping: 1e-6,
    };
    let solved = solve_assembly(&asm, &options)?;
    assert_eq!(solved.parts.len(), 10);
    assert_eq!(solved.equation_count, 54);
    assert_eq!(solved.moving_dof_count, 54);
    if solved.residual_inf > 1e-6 {
        return Err(AsmError::Unsolvable {
            residual_inf: solved.residual_inf,
            iterations: solved.iterations,
            detail: "residual_inf exceeded 1e-6".to_string(),
        });
    }

    let sheet = generate_orthographic_drawing(
        &solved,
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right],
        "10-Part Assembly Check",
    )?;
    let dxf_text = export_dxf_r12(&sheet)?;
    let out_path = write_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        "assembly_10part.dxf",
        dxf_text.as_bytes(),
        cfg.max_output_bytes,
    )?;

    let disk_dxf = read_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        "assembly_10part.dxf",
        cfg.max_input_bytes,
    )?;
    let report = verify_dxf_round_trip(&sheet, &disk_dxf, cfg.length_tol_mm)?;

    println!("asm_dxf_check OK");
    println!("  parts: {} (moving_dof_count={})", solved.parts.len(), solved.moving_dof_count);
    println!(
        "  mates: {} (equation_count={})",
        asm.mates.len(),
        solved.equation_count
    );
    println!(
        "  solver: iterations={}, residual_inf={:.3e}, residual_l2={:.3e}",
        solved.iterations, solved.residual_inf, solved.residual_l2
    );
    println!(
        "  drawing: views={}, sheet_min=[{:.2}, {:.2}], sheet_max=[{:.2}, {:.2}]",
        sheet.views.len(),
        sheet.sheet_min[0],
        sheet.sheet_min[1],
        sheet.sheet_max[0],
        sheet.sheet_max[1]
    );
    println!(
        "  dxf_round_trip: entities={} (lines={}, circles={}, arcs={}, texts={}, dims={}), max_coord_error_mm={:.3e}",
        report.entity_count,
        report.line_count,
        report.circle_count,
        report.arc_count,
        report.text_count,
        report.dimension_count,
        report.max_coord_error_mm
    );
    println!("  artifact: {}", out_path.display());

    Ok(())
}
