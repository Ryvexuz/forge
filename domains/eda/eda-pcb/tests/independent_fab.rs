//! Two synthetic, asymmetric drawings. The coordinates below are independent of
//! the footprint defaults, resolved_pads, the fab parsers and the round-trip verifier.
//! This reads the subset emitted for this drawing, without certifying a footprint.

use std::collections::BTreeMap;

use eda_pcb::{
    DesignRules, DrcViolationKind, EdaError, FabPackage, FabPackageOptions, FootprintPlacement,
    KeepoutZone,
    Layer::{self, BottomCopper, TopCopper},
    MountingHole, NetId, Netlist, NetlistEntry, PadDef, PadLayers, PadShape, PcbBoard, PinRef,
    RouterOptions, TraceSegment, Via, export_fab_package, route_board, run_drc,
};

const FEED: NetId = NetId(7);
const RETURN: NetId = NetId(41);

fn drawing() -> PcbBoard {
    let nets = [(FEED, "FEED", "1"), (RETURN, "RETURN", "2")].map(|(id, name, pin)| NetlistEntry {
        id,
        name: name.into(),
        pins: vec![PinRef::new("J1", pin), PinRef::new("U2", pin)],
    });
    let pin_to_net = nets
        .iter()
        .flat_map(|n| n.pins.iter().cloned().map(move |pin| (pin, n.id)))
        .collect();
    let mut board = PcbBoard::new(
        42.,
        30.,
        Netlist {
            nets: nets.into(),
            pin_to_net,
        },
    )
    .unwrap();
    let pad = |pin: &str, x, y, shape, drill_mm, layers| PadDef {
        pin: pin.into(),
        rel_x_mm: x,
        rel_y_mm: y,
        shape,
        drill_mm,
        layers,
    };
    board
        .add_placement(FootprintPlacement {
            refdes: "J1".into(),
            x_mm: 8.,
            y_mm: 15.,
            rotation_deg: 90.,
            side: TopCopper,
            pads: vec![
                pad(
                    "1",
                    -5.,
                    2.,
                    PadShape::Rect {
                        width_mm: 1.,
                        height_mm: 2.,
                    },
                    None,
                    PadLayers::TopOnly,
                ),
                pad(
                    "2",
                    5.,
                    -1.,
                    PadShape::Circle { diameter_mm: 1.8 },
                    Some(0.8),
                    PadLayers::ThroughHole,
                ),
            ],
        })
        .unwrap();
    // The viewer looks through the board from above. Mirror the component-side
    // drawing (-5,1), (5,-2) across its local Y axis before a 270-degree turn.
    // PadDef stores the explicit offsets for that side.
    board
        .add_placement(FootprintPlacement {
            refdes: "U2".into(),
            x_mm: 34.,
            y_mm: 15.,
            rotation_deg: 270.,
            side: BottomCopper,
            pads: vec![
                pad(
                    "1",
                    5.,
                    1.,
                    PadShape::Oblong {
                        width_mm: 1.2,
                        height_mm: 2.4,
                    },
                    None,
                    PadLayers::BottomOnly,
                ),
                pad(
                    "2",
                    -5.,
                    -2.,
                    PadShape::Rect {
                        width_mm: 1.8,
                        height_mm: 1.4,
                    },
                    None,
                    PadLayers::BottomOnly,
                ),
            ],
        })
        .unwrap();
    board.set_component_metadata("J1", "drawing-a", "A");
    board.set_component_metadata("U2", "drawing-b", "B");
    board
        .add_mounting_hole(MountingHole {
            x_mm: 4.,
            y_mm: 4.,
            drill_mm: 2.6,
        })
        .unwrap();
    board.vias.push(Via {
        net_id: FEED,
        x_mm: 20.,
        y_mm: 24.,
        pad_diameter_mm: 1.,
        drill_mm: 0.4,
    });
    let mut wire = |net_id, layer, width_mm, pts: &[[f64; 2]]| {
        board.traces.extend(pts.windows(2).map(|p| TraceSegment {
            net_id,
            layer,
            start: p[0],
            end: p[1],
            width_mm,
        }));
    };
    // The tracks cross at (15,20) without a layer change there.
    wire(
        FEED,
        TopCopper,
        0.4,
        &[[6., 10.], [15., 10.], [15., 24.], [20., 24.]],
    );
    wire(
        FEED,
        BottomCopper,
        0.4,
        &[[20., 24.], [38., 24.], [38., 10.], [35., 10.]],
    );
    wire(RETURN, BottomCopper, 0.6, &[[9., 20.], [32., 20.]]);
    board
}

fn export(board: &PcbBoard) -> Result<FabPackage, EdaError> {
    export_fab_package(
        board,
        None,
        &DesignRules::default(),
        &FabPackageOptions::default(),
    )
}

// Test-only reader. All lengths in this drawing are integer micrometres.
// Fail on unfamiliar geometry, unsupported commands or lost precision.
type Point = [i64; 2];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Aperture {
    Circle(i64),
    Rect(i64, i64),
    Oval(i64, i64),
}
use Aperture::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Ink {
    Flash(Point, Aperture),
    Line(Point, Point, i64),
}
use Ink::*;

fn microns(text: &str) -> i64 {
    let (whole, frac) = text.split_once('.').unwrap();
    assert!(frac.len() >= 3 && frac[3..].bytes().all(|v| v == b'0'));
    whole.parse::<i64>().unwrap() * 1000 + frac[..3].parse::<i64>().unwrap()
}

fn gerber(text: &str, function: &str) -> Vec<Ink> {
    let polarity = if function.starts_with("Soldermask") {
        "Negative"
    } else {
        "Positive"
    };
    let mut lines = text.lines();
    assert!(lines.next().unwrap().starts_with("%TF.GenerationSoftware,"));
    for expected in [
        format!("%TF.FileFunction,{function}*%"),
        format!("%TF.FilePolarity,{polarity}*%"),
        "%TF.Part,Single*%".into(),
        "%TF.SameCoordinates,Original*%".into(),
        "%FSLAX36Y36*%".into(),
        "%MOMM*%".into(),
        "%LPD*%".into(),
    ] {
        assert_eq!(lines.next().unwrap(), expected);
    }
    assert_eq!(lines.next_back(), Some("M02*"));
    let mut tools = BTreeMap::new();
    let mut tool = None;
    let mut pen = None;
    let mut ink = vec![];
    for line in lines {
        if let Some(add) = line.strip_prefix("%ADD") {
            let (id, size) = add.strip_suffix("*%").unwrap().split_once(',').unwrap();
            let (id, kind) = id.split_at(id.len() - 1);
            let aperture = match kind {
                "C" => Circle(microns(size)),
                "R" | "O" => {
                    let (w, h) = size.split_once('X').unwrap();
                    if kind == "R" {
                        Rect(microns(w), microns(h))
                    } else {
                        Oval(microns(w), microns(h))
                    }
                }
                _ => panic!("unknown aperture {line}"),
            };
            assert!(tools.insert(id, aperture).is_none());
        } else if let Some(id) = line.strip_prefix('D') {
            tool = Some(tools[id.strip_suffix('*').unwrap()]);
        } else if let Some(body) = line.strip_prefix('X') {
            let (x, tail) = body.split_once('Y').unwrap();
            let (y, op) = tail.split_once('D').unwrap();
            let coord = |v: &str| {
                let nm = v.parse::<i64>().unwrap();
                assert_eq!(nm % 1000, 0);
                nm / 1000
            };
            let point = [coord(x), coord(y)];
            match op {
                "01*" => {
                    let Circle(width) = tool.unwrap() else {
                        panic!("non-circular draw")
                    };
                    ink.push(Line(pen.unwrap(), point, width));
                }
                "02*" => (),
                "03*" => ink.push(Flash(point, tool.unwrap())),
                _ => panic!("unknown operation {line}"),
            }
            pen = Some(point);
        } else {
            assert!(
                line.starts_with("%TA.AperFunction,") || matches!(line, "%TD*%" | "G01*"),
                "{line}"
            );
        }
    }
    ink.sort();
    ink
}

fn holes(text: &str, kind: &str) -> Vec<(Point, i64)> {
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("M48"));
    assert_eq!(lines.next(), Some("METRIC,TZ"));
    assert_eq!(lines.next().unwrap(), format!(";TYPE={kind}"));
    let mut tools = BTreeMap::new();
    for line in lines.by_ref().take_while(|line| *line != "%") {
        let (tool, size) = line.split_once('C').unwrap();
        assert!(tools.insert(tool, microns(size)).is_none());
    }
    assert_eq!(lines.next(), Some("G90"));
    assert_eq!(lines.next(), Some("M71"));
    assert_eq!(lines.next_back(), Some("M30"));
    let mut size = None;
    let mut hits = vec![];
    for line in lines {
        if line.starts_with('T') {
            size = Some(tools[line]);
        } else {
            let (x, y) = line.strip_prefix('X').unwrap().split_once('Y').unwrap();
            hits.push(([microns(x), microns(y)], size.unwrap()));
        }
    }
    hits.sort();
    hits
}

const J1_1: Point = [6000, 10000];
const J1_2: Point = [9000, 20000];
const U2_1: Point = [35000, 10000];
const U2_2: Point = [32000, 20000];
const VIA: Point = [20000, 24000];

fn check_layer(text: &str, name: &str, mut drawing: Vec<Ink>) {
    drawing.sort();
    assert_eq!(gerber(text, name), drawing, "{name}");
}

#[test]
fn explicit_mirror_rotation_drills_and_openings_match_the_drawing() {
    let board = drawing();
    let report = run_drc(&board, &DesignRules::fab_ready()).unwrap();
    assert!(report.passed, "{:?}", report.violations);
    assert_eq!((report.routed_nets, report.total_nets), (2, 2));
    let fab = export(&board).unwrap();
    let top = Flash(J1_1, Rect(2000, 1000));
    let plated = Flash(J1_2, Circle(1800));
    let via = Flash(VIA, Circle(1000));
    let bot = [Flash(U2_1, Oval(2400, 1200)), Flash(U2_2, Rect(1400, 1800))];
    check_layer(
        &fab.top_copper_gtl,
        "Copper,L1,Top",
        vec![
            top,
            plated,
            via,
            Line(J1_1, [15000, 10000], 400),
            Line([15000, 10000], [15000, 24000], 400),
            Line([15000, 24000], VIA, 400),
        ],
    );
    check_layer(
        &fab.bottom_copper_gbl,
        "Copper,L2,Bot",
        vec![
            bot[0],
            bot[1],
            plated,
            via,
            Line(VIA, [38000, 24000], 400),
            Line([38000, 24000], [38000, 10000], 400),
            Line([38000, 10000], U2_1, 400),
            Line(J1_2, U2_2, 600),
        ],
    );
    check_layer(&fab.top_solder_paste_gtp, "Paste,Top", vec![top]);
    check_layer(&fab.bottom_solder_paste_gbp, "Paste,Bot", bot.to_vec());
    check_layer(
        &fab.top_solder_mask_gts,
        "Soldermask,Top",
        vec![Flash(J1_1, Rect(2100, 1100)), Flash(J1_2, Circle(1900))],
    );
    check_layer(
        &fab.bottom_solder_mask_gbs,
        "Soldermask,Bot",
        vec![
            Flash(U2_1, Oval(2500, 1300)),
            Flash(U2_2, Rect(1500, 1900)),
            Flash(J1_2, Circle(1900)),
        ],
    );
    check_layer(
        &fab.board_outline_gko,
        "Profile,NP",
        vec![
            Line([0, 0], [42000, 0], 100),
            Line([42000, 0], [42000, 30000], 100),
            Line([42000, 30000], [0, 30000], 100),
            Line([0, 30000], [0, 0], 100),
        ],
    );
    assert_eq!(
        holes(&fab.pth_drill_excellon, "PLATED"),
        [(J1_2, 800), (VIA, 400)]
    );
    assert_eq!(
        holes(&fab.npth_drill_excellon, "NON_PLATED"),
        [([4000, 4000], 2600)]
    );
    // Midpoints of the two rotated pad bounding boxes (not the placement origins).
    assert_eq!(
        fab.centroid_csv.lines().skip(1).collect::<Vec<_>>(),
        [
            "J1,drawing-a,A,7.4500,15.2000,90.0,Top",
            "U2,drawing-b,B,33.7500,15.1500,270.0,Bottom"
        ]
    );
}

// On this orthogonal drawing any flash or stroke is a rectangle swept by
// a disk. Keep the straight edges and radius separate to test actual contact.
fn core(ink: Ink) -> (Point, Point, i64) {
    match ink {
        Line(a, b, d) => {
            assert!(a[0] == b[0] || a[1] == b[1]);
            (a.min(b), a.max(b), d / 2)
        }
        Flash([x, y], shape) => {
            let (w, h, r) = match shape {
                Circle(d) => (d, d, d / 2),
                Rect(w, h) => (w, h, 0),
                Oval(w, h) => (w, h, w.min(h) / 2),
            };
            (
                [x - w / 2 + r, y - h / 2 + r],
                [x + w / 2 - r, y + h / 2 - r],
                r,
            )
        }
    }
}

fn contact(a: Ink, b: Ink) -> bool {
    let (a0, a1, r) = core(a);
    let (b0, b1, s) = core(b);
    let gap = |i: usize| (a0[i] - b1[i]).max(b0[i] - a1[i]).max(0);
    gap(0).pow(2) + gap(1).pow(2) <= (r + s).pow(2)
}

// Only matching plated hits and their two annuli join opposite sides.
// The pin names are probes on the drawing. There are no net names in the ink.
fn components(fab: &FabPackage) -> Vec<Vec<&'static str>> {
    let pth = holes(&fab.pth_drill_excellon, "PLATED");
    let mut pending: Vec<_> = gerber(&fab.top_copper_gtl, "Copper,L1,Top")
        .into_iter()
        .map(|i| (TopCopper, i))
        .chain(
            gerber(&fab.bottom_copper_gbl, "Copper,L2,Bot")
                .into_iter()
                .map(|i| (BottomCopper, i)),
        )
        .collect();
    let joined = |(layer, a): (Layer, Ink), (other, b): (Layer, Ink)| {
        if layer == other {
            return contact(a, b);
        }
        match (a, b) {
            (Flash(p, Circle(d)), Flash(q, Circle(e))) if p == q => {
                pth.iter().any(|&(xy, hole)| xy == p && hole < d.min(e))
            }
            _ => false,
        }
    };
    let mut groups = vec![];
    while let Some(seed) = pending.pop() {
        let mut flood = vec![seed];
        let mut pins = vec![];
        while let Some(node) = flood.pop() {
            match node {
                (TopCopper, Flash(J1_1, _)) => pins.push("J1.1"),
                (TopCopper, Flash(J1_2, _)) => pins.push("J1.2"),
                (BottomCopper, Flash(U2_1, _)) => pins.push("U2.1"),
                (BottomCopper, Flash(U2_2, _)) => pins.push("U2.2"),
                _ => (),
            }
            pending.retain(|&next| {
                if joined(node, next) {
                    flood.push(next);
                    false
                } else {
                    true
                }
            });
        }
        pins.sort();
        groups.push(pins);
    }
    groups.sort();
    groups
}

#[test]
fn physical_groups_need_plating_and_no_unintended_bridge() {
    let fab = export(&drawing()).unwrap();
    assert_eq!(
        components(&fab),
        [vec!["J1.1", "U2.1"], vec!["J1.2", "U2.2"]]
    );
    let mut open = fab.clone();
    open.pth_drill_excellon = open.pth_drill_excellon.replace("X20.000Y24.000\n", "");
    assert_eq!(
        components(&open),
        [vec!["J1.1"], vec!["J1.2", "U2.2"], vec!["U2.1"]]
    );
    let mut short = fab;
    // Extend RETURN to touch the interior of a FEED stroke. An endpoint-only
    // graph or a check counting tracks, pads and drills would miss this.
    short.bottom_copper_gbl = short
        .bottom_copper_gbl
        .replace("X32000000Y20000000D01*", "X38000000Y20000000D01*");
    assert_eq!(components(&short), [vec!["J1.1", "J1.2", "U2.1", "U2.2"]]);
}

fn refused(board: &PcbBoard, kind: DrcViolationKind) -> eda_pcb::DrcViolation {
    let drc = run_drc(board, &DesignRules::fab_ready()).unwrap();
    assert!(!drc.passed);
    let violation = drc
        .violations
        .iter()
        .find(|v| v.kind == kind)
        .unwrap_or_else(|| panic!("expected {kind:?}, got {drc:?}"));
    assert!(matches!(export(board), Err(EdaError::DrcViolation { .. })));
    violation.clone()
}

#[test]
fn net_ownership_cannot_be_inferred_from_identical_copper() {
    let mut board = drawing();
    let a = PinRef::new("U2", "1");
    let b = PinRef::new("U2", "2");
    // Corrupt the index only, then perform a consistent schematic swap:
    // unchanged copper now shorts both nets and leaves their pins unconnected.
    board.netlist.pin_to_net.insert(a.clone(), RETURN);
    board.netlist.pin_to_net.insert(b.clone(), FEED);
    assert!(matches!(export(&board), Err(EdaError::InvalidInput { .. })));
    board.netlist.nets[0].pins[1] = b;
    board.netlist.nets[1].pins[1] = a;
    refused(&board, DrcViolationKind::ShortCircuit);
    refused(&board, DrcViolationKind::UnroutedNet);
    let mut wrong_hand = drawing();
    for pad in &mut wrong_hand.placements[1].pads {
        pad.rel_x_mm *= -1.;
    }
    refused(&wrong_hand, DrcViolationKind::UnroutedNet);
}

#[test]
fn annular_ring_boundary_layer_specific_keepout_and_orphan() {
    let mut board = drawing();
    // (0.700 - 0.400) / 2 = 0.150 mm at the via.
    board.vias[0].pad_diameter_mm = 0.700;
    export(&board).unwrap();
    board.vias[0].pad_diameter_mm = 0.698;
    let v = refused(&board, DrcViolationKind::AnnularRing);
    assert_eq!(v.location_mm, [20., 24.]);
    assert!((v.measured_mm - 0.149).abs() < 1e-12);
    assert_eq!(v.required_mm, 0.15);

    let mut board = drawing();
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 25.,
            max_x_mm: 26.,
            min_y_mm: 19.5,
            max_y_mm: 20.5,
            layer: Some(TopCopper),
        })
        .unwrap();
    export(&board).unwrap();
    board.keepouts[0].layer = Some(BottomCopper);
    let v = refused(&board, DrcViolationKind::KeepoutViolation);
    assert_eq!(v.layer, Some(BottomCopper));

    let mut board = drawing();
    board.traces.push(TraceSegment {
        net_id: FEED,
        layer: TopCopper,
        start: [21., 5.],
        end: [24., 5.],
        width_mm: 0.4,
    });
    assert!(run_drc(&board, &DesignRules::default()).unwrap().passed);
    let v = refused(&board, DrcViolationKind::OrphanTrace);
    assert_eq!(v.location_mm, [22.5, 5.]);
}

#[test]
fn both_sides_blocked_no_partial_route_can_be_exported() {
    let mut board = drawing();
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 11.,
            max_x_mm: 12.,
            min_y_mm: 0.,
            max_y_mm: 30.,
            layer: None,
        })
        .unwrap();
    let options = RouterOptions {
        grid_pitch_mm: 1.,
        ..RouterOptions::default()
    };
    // The router treats existing tracks and vias as fixed. A connectivity
    // count alone cannot certify those tracks against a newly added wall.
    let fixed = board.clone();
    let summary = route_board(&mut board, &options).unwrap();
    assert_eq!((summary.routed_nets, summary.total_nets), (2, 2));
    assert_eq!(board, fixed);
    refused(&board, DrcViolationKind::KeepoutViolation);

    // Now force a real search from the same pads. The wall cuts the full
    // board height on both layers and separates both pairs of terminals.
    board.traces.clear();
    board.vias.clear();
    let failure = route_board(&mut board, &options).unwrap_err();
    let EdaError::RoutingFailed {
        mut unrouted_nets, ..
    } = failure
    else {
        panic!("expected two blocked nets, got {failure}")
    };
    unrouted_nets.sort();
    assert_eq!(unrouted_nets, ["FEED", "RETURN"]);
    let drc = run_drc(&board, &DesignRules::fab_ready()).unwrap();
    assert_eq!((drc.routed_nets, drc.total_nets), (0, 2));
    refused(&board, DrcViolationKind::UnroutedNet);

    board.keepouts.clear();
    let repaired = route_board(&mut board, &options).unwrap();
    assert_eq!((repaired.routed_nets, repaired.total_nets), (2, 2));
    export(&board).unwrap();
}
