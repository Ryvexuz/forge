//! GAP-10x: Gerber X2 file polarity + aperture attributes on the fab-package
//! export path, and byte-for-byte stability of the legacy (non-X2) export path.
//!
//! References are to the Ucamco Gerber Layer Format Specification,
//! Revision 2024.05.

use std::collections::{BTreeMap, BTreeSet};

use eda_pcb::{
    DesignRules, EdaError, FabPackage, FabPackageOptions, FootprintPlacement, GerberPrimitive,
    Layer, MountingHole, NetId, PadDef, PadLayers, PadShape, PcbBoard, PinDirection, PinRef,
    Schematic, SchematicComponent, SchematicNet, SchematicPin, TraceSegment, Via, compile_netlist,
    export_fab_files, export_fab_package, fab::export_outline, parse_gerber_rs274x,
    verify_fab_package,
};

fn passive(refdes: &str, footprint: &str) -> SchematicComponent {
    SchematicComponent {
        refdes: refdes.to_string(),
        footprint: footprint.to_string(),
        value: "VAL".to_string(),
        pins: ["1", "2"]
            .iter()
            .map(|p| SchematicPin {
                name: (*p).to_string(),
                direction: PinDirection::Passive,
            })
            .collect(),
    }
}

fn two_pad_footprint(
    refdes: &str,
    [x_mm, y_mm]: [f64; 2],
    side: Layer,
    shape: PadShape,
    drill_mm: Option<f64>,
    layers: PadLayers,
    offsets: [[f64; 2]; 2],
) -> FootprintPlacement {
    FootprintPlacement {
        refdes: refdes.to_string(),
        x_mm,
        y_mm,
        rotation_deg: 0.0,
        side,
        pads: offsets
            .iter()
            .enumerate()
            .map(|(i, o)| PadDef {
                pin: (i + 1).to_string(),
                rel_x_mm: o[0],
                rel_y_mm: o[1],
                shape,
                drill_mm,
                layers,
            })
            .collect(),
    }
}

/// Hand-placed (router-independent) board exercising every aperture function the
/// exporter knows: a through-hole connector (ComponentPad), top and bottom SMD pads
/// (SMDPad,CuDef), a via (ViaPad), tracks on both layers (Conductor) and an NPTH
/// mounting hole. The 0.6 mm N1 track deliberately has the same circular shape as
/// the 0.6 mm via pad so that "one function, one aperture" is exercised.
fn build_fixture() -> (Schematic, PcbBoard) {
    let mut sch = Schematic::new();
    sch.add_component(passive("J1", "HDR-1X2")).unwrap();
    sch.add_component(passive("R1", "R0805")).unwrap();
    sch.add_component(passive("C1", "C0805")).unwrap();
    for (name, a, b) in [
        ("N1", ("J1", "1"), ("R1", "1")),
        ("N2", ("J1", "2"), ("C1", "1")),
        ("N3", ("R1", "2"), ("C1", "2")),
    ] {
        sch.add_net(SchematicNet {
            name: name.to_string(),
            pins: vec![PinRef::new(a.0, a.1), PinRef::new(b.0, b.1)],
        })
        .unwrap();
    }
    let netlist = compile_netlist(&sch).unwrap();
    let net = |name: &str| -> NetId {
        netlist
            .nets
            .iter()
            .find(|n| n.name == name)
            .map(|n| n.id)
            .unwrap()
    };
    let (n1, n2, n3) = (net("N1"), net("N2"), net("N3"));

    let mut board = PcbBoard::new(50.0, 40.0, netlist).unwrap();
    board
        .add_placement(two_pad_footprint(
            "J1",
            [10.0, 20.0],
            Layer::TopCopper,
            PadShape::Circle { diameter_mm: 1.6 },
            Some(0.9),
            PadLayers::ThroughHole,
            [[0.0, -2.54], [0.0, 2.54]],
        ))
        .unwrap();
    let smd = PadShape::Rect {
        width_mm: 1.0,
        height_mm: 1.2,
    };
    board
        .add_placement(two_pad_footprint(
            "R1",
            [30.0, 15.0],
            Layer::TopCopper,
            smd,
            None,
            PadLayers::TopOnly,
            [[-1.5, 0.0], [1.5, 0.0]],
        ))
        .unwrap();
    board
        .add_placement(two_pad_footprint(
            "C1",
            [30.0, 28.0],
            Layer::BottomCopper,
            smd,
            None,
            PadLayers::BottomOnly,
            [[-1.5, 0.0], [1.5, 0.0]],
        ))
        .unwrap();
    board
        .add_mounting_hole(MountingHole {
            x_mm: 45.0,
            y_mm: 35.0,
            drill_mm: 3.2,
        })
        .unwrap();

    let mut track = |net_id: NetId, layer: Layer, pts: &[[f64; 2]], width_mm: f64| {
        for w in pts.windows(2) {
            board.traces.push(TraceSegment {
                net_id,
                layer,
                start: w[0],
                end: w[1],
                width_mm,
            });
        }
    };
    track(
        n1,
        Layer::TopCopper,
        &[[10.0, 17.46], [14.0, 15.0], [28.5, 15.0]],
        0.6,
    );
    track(
        n2,
        Layer::BottomCopper,
        &[[10.0, 22.54], [14.0, 28.0], [28.5, 28.0]],
        0.25,
    );
    track(n3, Layer::TopCopper, &[[31.5, 15.0], [36.0, 15.0]], 0.25);
    track(
        n3,
        Layer::BottomCopper,
        &[[36.0, 15.0], [36.0, 28.0], [31.5, 28.0]],
        0.25,
    );
    board.vias.push(Via {
        net_id: n3,
        x_mm: 36.0,
        y_mm: 15.0,
        pad_diameter_mm: 0.6,
        drill_mm: 0.3,
    });
    (sch, board)
}

/// `(file name, file text, .FileFunction, .FilePolarity, sorted .AperFunction set)`.
type LayerExpectation<'a> = (
    &'static str,
    &'a str,
    &'static str,
    &'static str,
    Vec<&'static str>,
);

/// `(.AperFunction, x, y, is_flash)` of a D01 draw end point or D03 flash, in file units.
type ScannedObject = (String, i64, i64, bool);

fn build_package() -> (PcbBoard, FabPackage) {
    let (sch, board) = build_fixture();
    let pkg = export_fab_package(
        &board,
        Some(&sch),
        &DesignRules::fab_ready(),
        &FabPackageOptions::default(),
    )
    .expect("fixture must export a fab package");
    (board, pkg)
}

/// The nine Gerber layers of the package with their expected `.FileFunction`,
/// `.FilePolarity` (spec §5.6.4: solder mask images are the openings, hence
/// Negative; everything else Positive) and the exact set of `.AperFunction`
/// values the layer must define (spec §5.6.10).
fn layer_expectations(pkg: &FabPackage) -> Vec<LayerExpectation<'_>> {
    let copper = vec!["ComponentPad", "Conductor", "SMDPad,CuDef", "ViaPad"];
    vec![
        (
            "top_copper.gtl",
            pkg.top_copper_gtl.as_str(),
            "Copper,L1,Top",
            "Positive",
            copper.clone(),
        ),
        (
            "bottom_copper.gbl",
            pkg.bottom_copper_gbl.as_str(),
            "Copper,L2,Bot",
            "Positive",
            copper,
        ),
        (
            "top_mask.gts",
            pkg.top_solder_mask_gts.as_str(),
            "Soldermask,Top",
            "Negative",
            vec!["Material"],
        ),
        (
            "bottom_mask.gbs",
            pkg.bottom_solder_mask_gbs.as_str(),
            "Soldermask,Bot",
            "Negative",
            vec!["Material"],
        ),
        (
            "top_silk.gto",
            pkg.top_silkscreen_gto.as_str(),
            "Legend,Top",
            "Positive",
            vec!["Material"],
        ),
        (
            "bottom_silk.gbo",
            pkg.bottom_silkscreen_gbo.as_str(),
            "Legend,Bot",
            "Positive",
            vec!["Material"],
        ),
        (
            "top_paste.gtp",
            pkg.top_solder_paste_gtp.as_str(),
            "Paste,Top",
            "Positive",
            vec!["Material"],
        ),
        (
            "bottom_paste.gbp",
            pkg.bottom_solder_paste_gbp.as_str(),
            "Paste,Bot",
            "Positive",
            vec!["Material"],
        ),
        (
            "board_outline.gko",
            pkg.board_outline_gko.as_str(),
            "Profile,NP",
            "Positive",
            vec!["Profile"],
        ),
    ]
}

/// Minimal independent scanner (does not use the crate's parser): returns
/// `d_code -> AperFunction value` from the `%TA*%`/`%ADD*%`/`%TD*%` sequence, plus
/// every flash/draw endpoint as `(function, x, y, is_flash)` in file units.
fn scan_functions(text: &str) -> (BTreeMap<u32, String>, Vec<ScannedObject>) {
    let mut dict: Option<String> = None;
    let mut ap_fn = BTreeMap::new();
    let mut objects = Vec::new();
    let mut current: Option<u32> = None;
    for line in text.lines() {
        if let Some(v) = line
            .strip_prefix("%TA.AperFunction,")
            .and_then(|r| r.strip_suffix("*%"))
        {
            dict = Some(v.to_string());
        } else if line == "%TD*%" {
            dict = None;
        } else if let Some(rest) = line.strip_prefix("%ADD") {
            let d: u32 = rest
                .chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .unwrap();
            let f = dict
                .clone()
                .unwrap_or_else(|| panic!("aperture D{d} defined without .AperFunction"));
            ap_fn.insert(d, f);
        } else if let Some(d) = line
            .strip_prefix('D')
            .and_then(|r| r.strip_suffix('*'))
            .and_then(|r| r.parse::<u32>().ok())
        {
            current = Some(d);
        } else if let Some(body) = line.strip_prefix('X') {
            let (x, rest) = body.split_once('Y').unwrap();
            let (y, op) = rest.split_at(rest.len() - 4);
            let d = current.expect("object before aperture selection");
            if op != "D02*" {
                objects.push((
                    ap_fn[&d].clone(),
                    x.parse().unwrap(),
                    y.parse().unwrap(),
                    op == "D03*",
                ));
            }
        }
    }
    (ap_fn, objects)
}

#[test]
fn legacy_export_is_byte_identical_to_pre_x2_golden() {
    // Goldens were written by the pre-GAP-10x code (forge 36404311) for this fixture.
    let (_sch, board) = build_fixture();
    let fab = export_fab_files(&board).expect("legacy export");
    assert_eq!(
        fab.top_copper_gbr,
        include_str!("golden/legacy_top_copper.gbr")
    );
    assert_eq!(
        fab.bottom_copper_gbr,
        include_str!("golden/legacy_bottom_copper.gbr")
    );
    assert_eq!(fab.drill_excellon, include_str!("golden/legacy_drill.drl"));
    assert_eq!(
        export_outline(&board).expect("legacy outline"),
        include_str!("golden/legacy_outline.gbr")
    );
    for text in [&fab.top_copper_gbr, &fab.bottom_copper_gbr] {
        assert!(
            !text.contains("%T"),
            "legacy Gerber must not carry X2 attributes"
        );
        // Legacy keeps shape-only aperture keying: the 0.6 mm track and 0.6 mm via
        // share one aperture there.
        parse_gerber_rs274x(text).expect("legacy Gerber still parses");
    }
    assert_eq!(fab.top_copper_gbr.matches("C,0.600000*%").count(), 1);
}

#[test]
fn x2_header_has_file_attributes_in_order_with_polarity_and_crate_version() {
    let (_board, pkg) = build_package();
    let generation = format!(
        "%TF.GenerationSoftware,Broadsword,eda-pcb,{}*%",
        env!("CARGO_PKG_VERSION")
    );
    for (name, text, function, polarity, _) in layer_expectations(&pkg) {
        let lines: Vec<&str> = text.lines().collect();
        let expected_header = [
            generation.clone(),
            format!("%TF.FileFunction,{function}*%"),
            format!("%TF.FilePolarity,{polarity}*%"),
            "%TF.Part,Single*%".to_string(),
            "%TF.SameCoordinates,Original*%".to_string(),
            "%FSLAX36Y36*%".to_string(),
            "%MOMM*%".to_string(),
            "%LPD*%".to_string(),
        ];
        assert_eq!(
            lines[..expected_header.len()],
            expected_header
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()[..],
            "{name}: X2 header (file attributes must precede graphics, spec §5.2/§5.6.4)"
        );
        assert_eq!(
            text.matches("%TF.FilePolarity").count(),
            1,
            "{name}: exactly one .FilePolarity"
        );

        let parsed = parse_gerber_rs274x(text).expect("X2 layer parses");
        assert_eq!(parsed.file_function(), Some(function), "{name}");
        assert_eq!(parsed.file_polarity(), Some(polarity), "{name}");
        assert_eq!(
            parsed
                .file_attributes
                .get("GenerationSoftware")
                .map(String::as_str),
            Some(format!("Broadsword,eda-pcb,{}", env!("CARGO_PKG_VERSION")).as_str()),
            "{name}"
        );
    }
}

#[test]
fn x2_every_aperture_definition_is_preceded_by_aperfunction_and_dictionary_is_reset() {
    let (_board, pkg) = build_package();
    for (name, text, _, _, expected_fns) in layer_expectations(&pkg) {
        let lines: Vec<&str> = text.lines().collect();
        let add_idx: Vec<usize> = (0..lines.len())
            .filter(|&i| lines[i].starts_with("%ADD"))
            .collect();
        assert!(
            !add_idx.is_empty(),
            "{name}: fixture layer must not be empty"
        );
        for &i in &add_idx {
            assert!(
                lines[i - 1].starts_with("%TA.AperFunction,") && lines[i - 1].ends_with("*%"),
                "{name}: `{}` must be immediately preceded by %TA.AperFunction (spec §5.3), got `{}`",
                lines[i],
                lines[i - 1]
            );
        }
        let last_add = *add_idx.last().unwrap();
        assert_eq!(
            lines[last_add + 1],
            "%TD*%",
            "{name}: attribute dictionary cleared after the aperture list (spec §5.5)"
        );
        assert_eq!(text.matches("%TD*%").count(), 1, "{name}");
        let first_ta = lines.iter().position(|l| l.starts_with("%TA")).unwrap();
        let lpd = lines.iter().position(|l| *l == "%LPD*%").unwrap();
        assert!(first_ta > lpd, "{name}: apertures follow the header");
        assert!(
            lines[last_add + 2..]
                .iter()
                .all(|l| !l.starts_with("%TA") && !l.starts_with("%ADD")),
            "{name}: no aperture attribute/definition after %TD*%"
        );

        let (ap_fn, _) = scan_functions(text);
        let got: BTreeSet<&str> = ap_fn.values().map(String::as_str).collect();
        let want: BTreeSet<&str> = expected_fns.iter().copied().collect();
        assert_eq!(got, want, "{name}: .AperFunction set");

        // The crate parser attaches the same dictionary to the same D-codes.
        let parsed = parse_gerber_rs274x(text).unwrap();
        assert_eq!(parsed.aperture_count, ap_fn.len(), "{name}");
        for (d, f) in &ap_fn {
            assert_eq!(
                parsed.aperture_function(*d),
                Some(f.as_str()),
                "{name} D{d}"
            );
        }
        assert_eq!(parsed.primitive_apertures.len(), parsed.primitives.len());
    }
}

#[test]
fn x2_copper_objects_carry_pad_via_and_conductor_functions() {
    let (board, pkg) = build_package();
    let um = |v: f64| (v * 1_000_000.0_f64).round() as i64;

    for (name, text, layer) in [
        ("top", pkg.top_copper_gtl.as_str(), Layer::TopCopper),
        (
            "bottom",
            pkg.bottom_copper_gbl.as_str(),
            Layer::BottomCopper,
        ),
    ] {
        let (ap_fn, objects) = scan_functions(text);

        // One function, one aperture (spec §5.6.10): the 0.6 mm via pad must not
        // share an aperture with any 0.6 mm track even though the shapes match.
        let c06: Vec<u32> = text
            .lines()
            .filter_map(|l| l.strip_prefix("%ADD"))
            .filter(|r| r.ends_with("C,0.600000*%"))
            .map(|r| r.split('C').next().unwrap().parse().unwrap())
            .collect();
        assert!(c06.iter().any(|d| ap_fn[d] == "ViaPad"), "{name}");
        if layer == Layer::TopCopper {
            assert_eq!(c06.len(), 2, "{name}: 0.6 mm Conductor and ViaPad split");
            assert!(c06.iter().any(|d| ap_fn[d] == "Conductor"), "{name}");
        }

        let flashes: BTreeMap<(i64, i64), String> = objects
            .iter()
            .filter(|o| o.3)
            .map(|o| ((o.1, o.2), o.0.clone()))
            .collect();
        for pad in board.resolved_pads().unwrap() {
            if !pad.layers.includes(layer) {
                continue;
            }
            let want = if pad.drill_mm.is_some() {
                "ComponentPad"
            } else {
                "SMDPad,CuDef"
            };
            assert_eq!(
                flashes
                    .get(&(um(pad.x_mm), um(pad.y_mm)))
                    .map(String::as_str),
                Some(want),
                "{name} pad {}.{}",
                pad.pin_ref.refdes,
                pad.pin_ref.pin
            );
        }
        for via in &board.vias {
            assert_eq!(
                flashes
                    .get(&(um(via.x_mm), um(via.y_mm)))
                    .map(String::as_str),
                Some("ViaPad"),
                "{name} via"
            );
        }
        assert!(
            objects.iter().filter(|o| !o.3).all(|o| o.0 == "Conductor"),
            "{name}: all copper draws are Conductor"
        );
        assert!(objects.iter().any(|o| !o.3), "{name}: fixture has tracks");
    }

    // Spot-check concrete values from the hand-placed fixture.
    let (_, top) = scan_functions(&pkg.top_copper_gtl);
    let at = |x: i64, y: i64| {
        top.iter()
            .find(|o| o.3 && o.1 == x && o.2 == y)
            .map(|o| o.0.as_str())
    };
    assert_eq!(at(10_000_000, 17_460_000), Some("ComponentPad")); // J1.1
    assert_eq!(at(28_500_000, 15_000_000), Some("SMDPad,CuDef")); // R1.1
    assert_eq!(at(36_000_000, 15_000_000), Some("ViaPad"));
    let (_, outline) = scan_functions(&pkg.board_outline_gko);
    assert_eq!(outline.len(), 4);
    assert!(outline.iter().all(|o| o.0 == "Profile" && !o.3));
    let (_, mask) = scan_functions(&pkg.top_solder_mask_gts);
    assert!(!mask.is_empty() && mask.iter().all(|o| o.0 == "Material" && o.3));

    let report = verify_fab_package(&board, &pkg, &FabPackageOptions::default(), 1e-3)
        .expect("package with X2 attributes verifies");
    assert_eq!(report.pth_drill_hits, 3);
    assert_eq!(report.npth_drill_hits, 1);
}

fn expect_mismatch(result: Result<impl std::fmt::Debug, EdaError>, needle: &str) {
    match result {
        Err(EdaError::RoundTripMismatch { detail }) => assert!(
            detail.contains(needle),
            "mismatch detail `{detail}` should mention `{needle}`"
        ),
        other => panic!("expected RoundTripMismatch mentioning `{needle}`, got {other:?}"),
    }
}

#[test]
fn verify_rejects_tampered_polarity_and_aperture_functions() {
    let (board, pkg) = build_package();
    let opts = FabPackageOptions::default();

    let mut t = pkg.clone();
    t.top_solder_mask_gts = t
        .top_solder_mask_gts
        .replace("%TF.FilePolarity,Negative*%", "%TF.FilePolarity,Positive*%");
    expect_mismatch(
        verify_fab_package(&board, &t, &opts, 1e-3),
        "top_mask.gts %TF.FilePolarity*% mismatch",
    );

    let mut t = pkg.clone();
    t.bottom_copper_gbl = t
        .bottom_copper_gbl
        .replace("%TF.FilePolarity,Positive*%\n", "");
    expect_mismatch(
        verify_fab_package(&board, &t, &opts, 1e-3),
        "bottom_copper.gbl %TF.FilePolarity*% mismatch",
    );

    // Relabel the via aperture as a component pad: shapes and coordinates are
    // unchanged, so only the attribute check can catch it.
    let mut t = pkg.clone();
    t.top_copper_gtl = t.top_copper_gtl.replace(
        "%TA.AperFunction,ViaPad*%",
        "%TA.AperFunction,ComponentPad*%",
    );
    expect_mismatch(
        verify_fab_package(&board, &t, &opts, 1e-3),
        "top_copper.gtl flash at (36.000000, 15.000000)",
    );

    // A track aperture claiming to be an SMD pad is not a legal draw function.
    let mut t = pkg.clone();
    t.bottom_copper_gbl = t.bottom_copper_gbl.replace(
        "%TA.AperFunction,Conductor*%",
        "%TA.AperFunction,SMDPad,CuDef*%",
    );
    expect_mismatch(
        verify_fab_package(&board, &t, &opts, 1e-3),
        "bottom_copper.gbl draw",
    );

    // Dropping every TA leaves apertures without a function.
    let mut t = pkg.clone();
    t.top_solder_paste_gtp = t
        .top_solder_paste_gtp
        .lines()
        .filter(|l| !l.starts_with("%TA"))
        .map(|l| format!("{l}\n"))
        .collect();
    expect_mismatch(
        verify_fab_package(&board, &t, &opts, 1e-3),
        "top_paste.gtp flash #0 has `.AperFunction` None",
    );

    // Outline draws must be Profile.
    let mut t = pkg;
    t.board_outline_gko = t
        .board_outline_gko
        .replace("%TA.AperFunction,Profile*%", "%TA.AperFunction,Material*%");
    expect_mismatch(
        verify_fab_package(&board, &t, &opts, 1e-3),
        "board_outline.gko draw #0",
    );
}

#[test]
fn parser_applies_ta_and_td_dictionary_semantics() {
    // Spec §5.3: an AD takes every aperture attribute in the dictionary; a later TA
    // with the same name replaces the value. §5.5: %TD<name>*% deletes one,
    // %TD*% deletes all; already-defined apertures keep their attributes.
    let text = "%TF.FileFunction,Copper,L1,Top*%\n\
                %TF.FilePolarity,Positive*%\n\
                %FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n\
                %TA.AperFunction,ComponentPad*%\n%ADD10C,1.000000*%\n\
                %TA.AperFunction,ViaPad*%\n%ADD11C,0.600000*%\n\
                %TD.AperFunction*%\n%ADD12C,0.250000*%\n\
                %TA.AperFunction,Conductor*%\n%TD*%\n%ADD13C,0.300000*%\n\
                G01*\nD11*\nX1000000Y1000000D03*\nD12*\nX0Y0D02*\nX1000000Y0D01*\nM02*\n";
    let parsed = parse_gerber_rs274x(text).unwrap();
    assert_eq!(parsed.file_polarity(), Some("Positive"));
    assert_eq!(parsed.aperture_function(10), Some("ComponentPad"));
    assert_eq!(parsed.aperture_function(11), Some("ViaPad"));
    assert_eq!(parsed.aperture_function(12), None);
    assert_eq!(parsed.aperture_function(13), None);
    assert!(parsed.aperture_attributes[&13].is_empty());
    assert_eq!(parsed.primitive_apertures, vec![11, 12]);
    assert_eq!(parsed.primitive_function(0), Some("ViaPad"));
    assert_eq!(parsed.primitive_function(1), None);
    assert!(matches!(
        parsed.primitives[0],
        GerberPrimitive::Flash { .. }
    ));

    let err = parse_gerber_rs274x("%FSLAX36Y36*%\n%MOMM*%\n%LPD*%\n%TA.*%\nM02*\n").unwrap_err();
    assert!(
        matches!(err, EdaError::GerberFormat { line: 4, .. }),
        "{err:?}"
    );
}
