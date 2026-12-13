use std::path::PathBuf;

use eda_pcb::{
    compile_netlist, discover_broadsword_scratch_dir, enforce_drc, export_fab_files_with_rules,
    read_scratch_artifact, route_board, run_erc, verify_fab_round_trip, write_scratch_artifact,
    DesignRules, EdaConfig, FootprintPlacement, KeepoutZone, Layer, PadDef, PadLayers, PadShape,
    PcbBoard, PinDirection, PinRef, RouterOptions, Schematic, SchematicComponent, SchematicNet,
    SchematicPin,
};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = EdaConfig::load_from_crate_dir(&crate_dir)?;

    let mut schematic = Schematic::new();
    schematic.add_component(SchematicComponent {
        refdes: "J1".to_string(),
        footprint: "HDR_1x4".to_string(),
        value: "CON4".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::PowerOut,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Output,
            },
            SchematicPin {
                name: "3".to_string(),
                direction: PinDirection::Output,
            },
            SchematicPin {
                name: "4".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })?;

    schematic.add_component(SchematicComponent {
        refdes: "U1".to_string(),
        footprint: "SOIC6".to_string(),
        value: "DRV6".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::PowerIn,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Input,
            },
            SchematicPin {
                name: "3".to_string(),
                direction: PinDirection::Input,
            },
            SchematicPin {
                name: "4".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "5".to_string(),
                direction: PinDirection::Output,
            },
            SchematicPin {
                name: "6".to_string(),
                direction: PinDirection::Bidirectional,
            },
        ],
    })?;

    schematic.add_component(SchematicComponent {
        refdes: "R1".to_string(),
        footprint: "0805".to_string(),
        value: "1k".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })?;

    schematic.add_component(SchematicComponent {
        refdes: "C1".to_string(),
        footprint: "0805".to_string(),
        value: "100nF".to_string(),
        pins: vec![
            SchematicPin {
                name: "1".to_string(),
                direction: PinDirection::Passive,
            },
            SchematicPin {
                name: "2".to_string(),
                direction: PinDirection::Passive,
            },
        ],
    })?;

    schematic.add_net(SchematicNet {
        name: "VCC".to_string(),
        pins: vec![PinRef::new("J1", "1"), PinRef::new("U1", "1")],
    })?;
    schematic.add_net(SchematicNet {
        name: "SIG_A".to_string(),
        pins: vec![
            PinRef::new("J1", "2"),
            PinRef::new("U1", "2"),
            PinRef::new("R1", "1"),
        ],
    })?;
    schematic.add_net(SchematicNet {
        name: "SIG_B".to_string(),
        pins: vec![PinRef::new("J1", "3"), PinRef::new("U1", "3")],
    })?;
    schematic.add_net(SchematicNet {
        name: "GND".to_string(),
        pins: vec![
            PinRef::new("J1", "4"),
            PinRef::new("U1", "4"),
            PinRef::new("C1", "2"),
        ],
    })?;
    schematic.add_net(SchematicNet {
        name: "OUT_C".to_string(),
        pins: vec![PinRef::new("U1", "5"), PinRef::new("R1", "2")],
    })?;
    schematic.add_net(SchematicNet {
        name: "SIG_D".to_string(),
        pins: vec![PinRef::new("U1", "6"), PinRef::new("C1", "1")],
    })?;

    run_erc(&schematic)?;
    let netlist = compile_netlist(&schematic)?;

    let mut board = PcbBoard::new(50.0, 40.0, netlist)?;

    board.add_placement(FootprintPlacement {
        refdes: "J1".to_string(),
        x_mm: 8.0,
        y_mm: 20.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            PadDef {
                pin: "1".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: -4.5,
                shape: PadShape::Circle { diameter_mm: 1.6 },
                drill_mm: Some(0.8),
                layers: PadLayers::ThroughHole,
            },
            PadDef {
                pin: "2".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: -1.5,
                shape: PadShape::Circle { diameter_mm: 1.6 },
                drill_mm: Some(0.8),
                layers: PadLayers::ThroughHole,
            },
            PadDef {
                pin: "3".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: 1.5,
                shape: PadShape::Circle { diameter_mm: 1.6 },
                drill_mm: Some(0.8),
                layers: PadLayers::ThroughHole,
            },
            PadDef {
                pin: "4".to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: 4.5,
                shape: PadShape::Circle { diameter_mm: 1.6 },
                drill_mm: Some(0.8),
                layers: PadLayers::ThroughHole,
            },
        ],
    })?;

    board.add_placement(FootprintPlacement {
        refdes: "U1".to_string(),
        x_mm: 25.0,
        y_mm: 20.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            PadDef {
                pin: "1".to_string(),
                rel_x_mm: -4.0,
                rel_y_mm: 3.0,
                shape: PadShape::Rect {
                    width_mm: 1.2,
                    height_mm: 0.8,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "2".to_string(),
                rel_x_mm: -4.0,
                rel_y_mm: 0.0,
                shape: PadShape::Rect {
                    width_mm: 1.2,
                    height_mm: 0.8,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "3".to_string(),
                rel_x_mm: -4.0,
                rel_y_mm: -3.0,
                shape: PadShape::Rect {
                    width_mm: 1.2,
                    height_mm: 0.8,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "4".to_string(),
                rel_x_mm: 4.0,
                rel_y_mm: -3.0,
                shape: PadShape::Rect {
                    width_mm: 1.2,
                    height_mm: 0.8,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "5".to_string(),
                rel_x_mm: 4.0,
                rel_y_mm: 0.0,
                shape: PadShape::Rect {
                    width_mm: 1.2,
                    height_mm: 0.8,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "6".to_string(),
                rel_x_mm: 4.0,
                rel_y_mm: 3.0,
                shape: PadShape::Rect {
                    width_mm: 1.2,
                    height_mm: 0.8,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
        ],
    })?;

    board.add_placement(FootprintPlacement {
        refdes: "R1".to_string(),
        x_mm: 40.0,
        y_mm: 27.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            PadDef {
                pin: "1".to_string(),
                rel_x_mm: -2.0,
                rel_y_mm: 0.0,
                shape: PadShape::Oblong {
                    width_mm: 1.2,
                    height_mm: 1.0,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "2".to_string(),
                rel_x_mm: 2.0,
                rel_y_mm: 0.0,
                shape: PadShape::Oblong {
                    width_mm: 1.2,
                    height_mm: 1.0,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
        ],
    })?;

    board.add_placement(FootprintPlacement {
        refdes: "C1".to_string(),
        x_mm: 40.0,
        y_mm: 13.0,
        rotation_deg: 0.0,
        side: Layer::TopCopper,
        pads: vec![
            PadDef {
                pin: "1".to_string(),
                rel_x_mm: -2.0,
                rel_y_mm: 0.0,
                shape: PadShape::Oblong {
                    width_mm: 1.2,
                    height_mm: 1.0,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
            PadDef {
                pin: "2".to_string(),
                rel_x_mm: 2.0,
                rel_y_mm: 0.0,
                shape: PadShape::Oblong {
                    width_mm: 1.2,
                    height_mm: 1.0,
                },
                drill_mm: None,
                layers: PadLayers::TopOnly,
            },
        ],
    })?;

    // Top-copper keepout bridge between J1 and U1 forces layer transition via Vias
    board.add_keepout(KeepoutZone {
        min_x_mm: 14.0,
        min_y_mm: 10.0,
        max_x_mm: 16.0,
        max_y_mm: 30.0,
        layer: Some(Layer::TopCopper),
    })?;

    let router_opts = RouterOptions {
        grid_pitch_mm: 0.25,
        trace_width_mm: cfg.min_trace_width_mm,
        clearance_mm: cfg.min_clearance_mm,
        via_pad_mm: cfg.min_drill_mm + 2.0 * cfg.min_annular_ring_mm,
        via_drill_mm: cfg.min_drill_mm,
        via_cost: 4.0,
        bend_cost: 0.15,
        octilinear: true,
        max_ripup_passes: cfg.max_ripup_passes,
    };

    let route_summary = route_board(&mut board, &router_opts)?;
    assert!(route_summary.via_count > 0, "expected vias on crossing 2-layer board");

    let rules = DesignRules {
        min_trace_width_mm: cfg.min_trace_width_mm,
        min_clearance_mm: cfg.min_clearance_mm,
        min_drill_mm: cfg.min_drill_mm,
        min_annular_ring_mm: cfg.min_annular_ring_mm,
        ..DesignRules::default()
    };
    let drc_report = enforce_drc(&board, &rules)?;

    let fab = export_fab_files_with_rules(&board, &rules)?;
    let scratch_root = discover_broadsword_scratch_dir(&crate_dir, cfg.max_root_search_levels)?;
    let top_path = write_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        "top_copper.gbr",
        fab.top_copper_gbr.as_bytes(),
        cfg.max_output_bytes,
    )?;
    let bot_path = write_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        "bottom_copper.gbr",
        fab.bottom_copper_gbr.as_bytes(),
        cfg.max_output_bytes,
    )?;
    let drl_path = write_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        "drill.drl",
        fab.drill_excellon.as_bytes(),
        cfg.max_output_bytes,
    )?;

    let disk_fab = eda_pcb::FabOutputs {
        top_copper_gbr: read_scratch_artifact(
            &scratch_root,
            &cfg.artifact_subdir,
            "top_copper.gbr",
            cfg.max_input_bytes,
        )?,
        bottom_copper_gbr: read_scratch_artifact(
            &scratch_root,
            &cfg.artifact_subdir,
            "bottom_copper.gbr",
            cfg.max_input_bytes,
        )?,
        drill_excellon: read_scratch_artifact(
            &scratch_root,
            &cfg.artifact_subdir,
            "drill.drl",
            cfg.max_input_bytes,
        )?,
    };

    let fab_report = verify_fab_round_trip(&board, &disk_fab, cfg.coord_tol_mm)?;

    println!(
        "eda_gerber_check PASS: board={}x{}mm nets={}/{} traces={} vias={} wirelength_mm={:.3} drc_violations={} top_draws={} top_flashes={} bottom_draws={} bottom_flashes={} drill_hits={} max_coord_err_mm={:.6} artifacts=[{}, {}, {}]",
        board.width_mm,
        board.height_mm,
        drc_report.routed_nets,
        drc_report.total_nets,
        route_summary.trace_segment_count,
        route_summary.via_count,
        route_summary.total_wirelength_mm,
        drc_report.violations.len(),
        fab_report.top_draws,
        fab_report.top_flashes,
        fab_report.bottom_draws,
        fab_report.bottom_flashes,
        fab_report.drill_hits,
        fab_report.max_coord_error_mm,
        top_path.display(),
        bot_path.display(),
        drl_path.display(),
    );

    Ok(())
}
