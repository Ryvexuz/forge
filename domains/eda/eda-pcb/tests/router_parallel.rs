//! Determinism and timing of the PCB router on multi-net boards.
//!
//! # Parallel search experiment (not adopted)
//!
//! The prototype searched nets speculatively on worker threads and committed them in the serial
//! order. A result was searched again if copper committed in the meantime came within rule distance
//! of any area that search had looked at. Routes were bit-identical to the serial router for 1, 2, 4
//! and 8 threads on every board below, but it was not clearly faster.
//!
//! Release build, 12-thread desktop shared with other jobs, best of 7 runs (best of 3 for the original
//! router where it took over 1.5 s), milliseconds:
//!
//! | board        | nets | original | indexed, 1 thread | indexed, 2 threads | indexed, 4 threads |
//! |--------------|-----:|---------:|------------------:|-------------------:|-------------------:|
//! | driver       |    6 |      123 |                66 |                100 |                 99 |
//! | mcu          |   44 |     1699 |               331 |                196 |                205 |
//! | mcu_crossed  |   44 |     2052 |               435 |                224 |                315 |
//! | channels_2x2 |   27 |      279 |                44 |                 49 |                 37 |
//! | channels_4x4 |  111 |     6433 |               292 |                304 |                320 |
//! | bus          |   32 |      891 |               121 |                 84 |                 63 |
//!
//! Nets that share a channel invalidate each other (mcu needed 74 searches for 44 nets at 4 threads)
//! and each search got slower with more threads running. The driver board, which mirrors the
//! acceptance board, lost a third of its speed.
//!
//! "Indexed" is what the router kept: the same serial search, with pads, traces and vias looked up
//! by area instead of scanned in full for every step. To use several cores, route separate boards
//! concurrently: all six take 1450 ms on 1 thread, 802 ms on 2 and 643 ms on 4.
//! `routes_are_identical_for_any_thread_count` checks and times that.
//!
//! None of these boards needs a rip-up pass, so parallel search during rip-up was not measured.
//!
//! Timings are printed, never asserted. To reproduce the single-thread column and the batch timing:
//! `cargo test --release -p eda-pcb --test router_parallel -- --nocapture --test-threads=1`

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use eda_pcb::{
    DesignRules, FootprintPlacement, KeepoutZone, Layer, PadDef, PadLayers, PadShape, PcbBoard,
    PinDirection, PinRef, RouteSummary, RouterOptions, Schematic, SchematicComponent, SchematicNet,
    SchematicPin, compile_netlist, enforce_drc, route_board,
};

struct Part {
    refdes: String,
    at: [f64; 2],
    rotation_deg: f64,
    pads: Vec<PadDef>,
}

#[derive(Default)]
struct BoardSpec {
    parts: Vec<Part>,
    nets: Vec<(String, Vec<PinRef>)>,
}

impl BoardSpec {
    fn part(
        &mut self,
        refdes: impl Into<String>,
        at: [f64; 2],
        rotation_deg: f64,
        pads: Vec<PadDef>,
    ) {
        self.parts.push(Part {
            refdes: refdes.into(),
            at,
            rotation_deg,
            pads,
        });
    }

    fn net<R: Into<String>>(
        &mut self,
        name: impl Into<String>,
        pins: impl IntoIterator<Item = (R, usize)>,
    ) {
        let pins = pins
            .into_iter()
            .map(|(refdes, pin)| PinRef::new(refdes, pin.to_string()))
            .collect();
        self.nets.push((name.into(), pins));
    }

    fn build(self, width_mm: f64, height_mm: f64) -> PcbBoard {
        let mut sch = Schematic::new();
        for part in &self.parts {
            sch.add_component(SchematicComponent {
                refdes: part.refdes.clone(),
                footprint: "FP".to_string(),
                value: "V".to_string(),
                pins: part
                    .pads
                    .iter()
                    .map(|p| SchematicPin {
                        name: p.pin.clone(),
                        direction: PinDirection::Passive,
                    })
                    .collect(),
            })
            .unwrap();
        }
        for (name, pins) in self.nets {
            sch.add_net(SchematicNet { name, pins }).unwrap();
        }
        let mut board = PcbBoard::new(width_mm, height_mm, compile_netlist(&sch).unwrap()).unwrap();
        for part in self.parts {
            board
                .add_placement(FootprintPlacement {
                    refdes: part.refdes,
                    x_mm: part.at[0],
                    y_mm: part.at[1],
                    rotation_deg: part.rotation_deg,
                    side: Layer::TopCopper,
                    pads: part.pads,
                })
                .unwrap();
        }
        board
    }
}

fn smd(pin: usize, x: f64, y: f64, width_mm: f64, height_mm: f64) -> PadDef {
    PadDef {
        pin: pin.to_string(),
        rel_x_mm: x,
        rel_y_mm: y,
        shape: PadShape::Rect {
            width_mm,
            height_mm,
        },
        drill_mm: None,
        layers: PadLayers::TopOnly,
    }
}

fn header(pins: usize) -> Vec<PadDef> {
    (0..pins)
        .map(|i| PadDef {
            pin: (i + 1).to_string(),
            rel_x_mm: 0.0,
            rel_y_mm: (i as f64 - (pins as f64 - 1.0) * 0.5) * 2.54,
            shape: PadShape::Circle { diameter_mm: 1.5 },
            drill_mm: Some(0.8),
            layers: PadLayers::ThroughHole,
        })
        .collect()
}

fn chip_0805() -> Vec<PadDef> {
    vec![smd(1, -1.0, 0.0, 1.0, 1.3), smd(2, 1.0, 0.0, 1.0, 1.3)]
}

/// Two-row gull-wing package, 1.27 mm pitch, numbered counter-clockwise from the top left.
fn soic(pins: usize) -> Vec<PadDef> {
    let side = pins / 2;
    let y = |i: usize| (i as f64 - (side as f64 - 1.0) * 0.5) * 1.27;
    (0..side)
        .map(|i| smd(i + 1, -2.7, y(i), 1.5, 0.6))
        .chain((0..side).map(|i| smd(side + i + 1, 2.7, y(side - 1 - i), 1.5, 0.6)))
        .collect()
}

/// TQFP-44: 0.8 mm pitch, 11 pins per side.
fn tqfp44() -> Vec<PadDef> {
    let along = |i: usize| (i as f64 - 5.0) * 0.8;
    (0..44)
        .map(|i| {
            let k = i % 11;
            match i / 11 {
                0 => smd(i + 1, -5.7, along(k), 1.5, 0.45),
                1 => smd(i + 1, along(k), 5.7, 0.45, 1.5),
                2 => smd(i + 1, 5.7, along(10 - k), 1.5, 0.45),
                _ => smd(i + 1, along(10 - k), -5.7, 0.45, 1.5),
            }
        })
        .collect()
}

/// The six-net driver board from `acceptance_e2e.rs`: header, SOIC-6, 0805 pair and a top-copper
/// keepout that forces every right-hand net through vias.
fn driver_board() -> PcbBoard {
    let mut s = BoardSpec::default();
    s.part(
        "J1",
        [8.0, 20.0],
        0.0,
        [-4.5, -1.5, 1.5, 4.5]
            .iter()
            .enumerate()
            .map(|(i, &y)| PadDef {
                pin: (i + 1).to_string(),
                rel_x_mm: 0.0,
                rel_y_mm: y,
                shape: PadShape::Circle { diameter_mm: 1.4 },
                drill_mm: Some(0.7),
                layers: PadLayers::ThroughHole,
            })
            .collect(),
    );
    s.part(
        "U1",
        [18.0, 20.0],
        0.0,
        vec![
            smd(1, -3.0, -3.0, 1.2, 1.0),
            smd(2, -3.0, 0.0, 1.2, 1.0),
            smd(3, -3.0, 3.0, 1.2, 1.0),
            smd(4, 3.0, 3.0, 1.2, 1.0),
            smd(5, 3.0, 0.0, 1.2, 1.0),
            smd(6, 3.0, -3.0, 1.2, 1.0),
        ],
    );
    let two_pad = || vec![smd(1, -2.0, 0.0, 1.4, 1.0), smd(2, 2.0, 0.0, 1.4, 1.0)];
    s.part("R1", [36.0, 28.0], 90.0, two_pad());
    s.part("C1", [36.0, 12.0], 180.0, two_pad());
    s.net("VCC", [("J1", 1), ("U1", 1), ("R1", 1)]);
    s.net("GND", [("J1", 2), ("U1", 2), ("C1", 2)]);
    s.net("SIG_A", [("U1", 3), ("J1", 3)]);
    s.net("SIG_B", [("U1", 4), ("J1", 4)]);
    s.net("SIG_C", [("U1", 5), ("R1", 2)]);
    s.net("SIG_D", [("U1", 6), ("C1", 1)]);
    let mut board = s.build(50.0, 40.0);
    board
        .add_keepout(KeepoutZone {
            min_x_mm: 26.0,
            min_y_mm: 0.0,
            max_x_mm: 28.0,
            max_y_mm: 40.0,
            layer: Some(Layer::TopCopper),
        })
        .unwrap();
    board
}

/// TQFP-44 breakout: every pin fans out to one of four edge headers. `crossed` swaps neighbouring
/// header pins so pairs of nets cross, which needs vias.
fn mcu_board(crossed: bool) -> PcbBoard {
    let mut s = BoardSpec::default();
    s.part("U1", [35.0, 30.0], 0.0, tqfp44());
    let headers = [
        ("J1", [6.0, 30.0], 0.0),
        ("J2", [35.0, 54.0], 90.0),
        ("J3", [64.0, 30.0], 0.0),
        ("J4", [35.0, 6.0], 90.0),
    ];
    for (refdes, at, rot) in headers {
        s.part(refdes, at, rot, header(11));
    }
    for pin in 1..=44 {
        let side = (pin - 1) / 11;
        let k = (pin - 1) % 11;
        // Sides 0 and 1 run with their header, 2 and 3 against it (90 degrees maps +y to -x).
        let header_pin = match side {
            0 | 3 => k,
            _ => 10 - k,
        };
        let header_pin = if crossed && header_pin < 10 {
            header_pin ^ 1
        } else {
            header_pin
        };
        s.net(
            format!("P{pin}"),
            [("U1", pin), (headers[side].0, header_pin + 1)],
        );
    }
    s.build(70.0, 60.0)
}

/// `cols * rows` identical SOIC-8 analog channels (six local nets each), chained by a
/// channel-to-channel link: many short independent nets plus a few long ones.
fn channel_card(cols: usize, rows: usize) -> PcbBoard {
    let mut s = BoardSpec::default();
    for row in 0..rows {
        for col in 0..cols {
            let c = row * cols + col;
            let [x, y] = [14.0 + 24.0 * col as f64, 9.0 + 16.0 * row as f64];
            let (u, r1, r2, c1, c2, j) = (
                format!("U{c}"),
                format!("RA{c}"),
                format!("RB{c}"),
                format!("CA{c}"),
                format!("CB{c}"),
                format!("J{c}"),
            );
            s.part(&u, [x, y], 0.0, soic(8));
            s.part(&r1, [x - 7.0, y - 3.0], 90.0, chip_0805());
            s.part(&r2, [x - 7.0, y + 3.0], 90.0, chip_0805());
            s.part(&c1, [x, y - 5.0], 0.0, chip_0805());
            s.part(&c2, [x, y + 5.0], 0.0, chip_0805());
            s.part(&j, [x + 7.0, y], 0.0, header(3));
            s.net(format!("IN{c}"), [(&u, 1), (&r1, 2)]);
            s.net(format!("FB{c}"), [(&u, 2), (&r2, 1)]);
            s.net(format!("BIAS{c}"), [(&u, 4), (&c2, 1), (&r2, 2)]);
            s.net(format!("VS{c}"), [(&u, 8), (&c1, 2), (&j, 1)]);
            s.net(format!("OUT{c}"), [(&u, 7), (&j, 2)]);
            s.net(format!("RET{c}"), [(&u, 5), (&c2, 2), (&j, 3)]);
            if c > 0 {
                s.net(format!("LINK{c}"), [(format!("U{}", c - 1), 6), (r1, 1)]);
            }
        }
    }
    s.build(24.0 * cols as f64 + 4.0, 16.0 * rows as f64 + 2.0)
}

/// Four 8-bit buses between two 16-pin headers and two SOIC-16 buffers: long nets that compete for
/// the same channels.
fn bus_board() -> PcbBoard {
    let mut s = BoardSpec::default();
    s.part("J1", [6.0, 25.0], 0.0, header(16));
    s.part("U1", [30.0, 13.0], 0.0, soic(16));
    s.part("U2", [30.0, 37.0], 0.0, soic(16));
    s.part("J2", [54.0, 25.0], 0.0, header(16));
    for i in 0..8 {
        s.net(format!("A{i}"), [("J1", i + 1), ("U1", i + 1)]);
        s.net(format!("B{i}"), [("J1", i + 9), ("U2", i + 1)]);
        s.net(format!("C{i}"), [("J2", i + 1), ("U1", 16 - i)]);
        s.net(format!("D{i}"), [("J2", i + 9), ("U2", 16 - i)]);
    }
    s.build(60.0, 50.0)
}

/// A board with the segment count, via count and wirelength the router produced before its obstacle
/// checks were indexed.
struct Case {
    name: &'static str,
    board: PcbBoard,
    segments: usize,
    vias: usize,
    wirelength_mm: f64,
}

fn cases() -> Vec<Case> {
    let case = |name, board, segments, vias, wirelength_mm| Case {
        name,
        board,
        segments,
        vias,
        wirelength_mm,
    };
    vec![
        case("driver", driver_board(), 35, 8, 120.40612512819946),
        case("mcu", mcu_board(false), 164, 0, 994.7916529674992),
        case("mcu_crossed", mcu_board(true), 186, 15, 1019.705282940883),
        case(
            "channels_2x2",
            channel_card(2, 2),
            127,
            0,
            228.72170861138395,
        ),
        case(
            "channels_4x4",
            channel_card(4, 4),
            525,
            0,
            1085.233441463576,
        ),
        case("bus", bus_board(), 120, 0, 713.8460178232964),
    ]
}

struct Routed {
    board: PcbBoard,
    summary: RouteSummary,
    elapsed: Duration,
}

fn route(case: &Case) -> Routed {
    let mut board = case.board.clone();
    let start = Instant::now();
    let summary = route_board(&mut board, &RouterOptions::default())
        .unwrap_or_else(|e| panic!("{}: {e:?}", case.name));
    Routed {
        board,
        summary,
        elapsed: start.elapsed(),
    }
}

/// Every routed coordinate, width and drill as exact bits, in output order.
fn route_bits(board: &PcbBoard) -> Vec<u64> {
    let mut bits = vec![board.traces.len() as u64, board.vias.len() as u64];
    for t in &board.traces {
        bits.extend([u64::from(t.net_id.0), t.layer.index() as u64]);
        bits.extend([t.start[0], t.start[1], t.end[0], t.end[1], t.width_mm].map(f64::to_bits));
    }
    for v in &board.vias {
        bits.push(u64::from(v.net_id.0));
        bits.extend([v.x_mm, v.y_mm, v.pad_diameter_mm, v.drill_mm].map(f64::to_bits));
    }
    bits
}

/// Routes every case on `threads` threads, each taking the next unrouted board.
fn route_batch(cases: &[Case], threads: usize) -> Vec<Routed> {
    let next = AtomicUsize::new(0);
    let slots: Vec<OnceLock<Routed>> = cases.iter().map(|_| OnceLock::new()).collect();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(case) = cases.get(i) else { break };
                    assert!(slots[i].set(route(case)).is_ok());
                }
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| slot.into_inner().expect("every board is routed"))
        .collect()
}

#[test]
fn indexed_checks_keep_the_original_routes_and_pass_drc() {
    for case in cases() {
        let routed = route(&case);
        println!(
            "{:<13} {:>3} nets {:>4} segments {:>3} vias {:>9.3} mm in {:>8.1} ms",
            case.name,
            routed.summary.total_nets,
            routed.summary.trace_segment_count,
            routed.summary.via_count,
            routed.summary.total_wirelength_mm,
            routed.elapsed.as_secs_f64() * 1e3,
        );
        assert_eq!(
            routed.summary.trace_segment_count, case.segments,
            "{}",
            case.name
        );
        assert_eq!(routed.summary.via_count, case.vias, "{}", case.name);
        let drift = (routed.summary.total_wirelength_mm - case.wirelength_mm).abs();
        assert!(
            drift < 1e-6,
            "{}: wirelength moved by {drift} mm",
            case.name
        );
        enforce_drc(&routed.board, &DesignRules::default())
            .unwrap_or_else(|e| panic!("{}: {e:?}", case.name));
    }
}

#[test]
fn routes_are_identical_for_any_thread_count() {
    let cases = cases();
    let mut reference: Option<Vec<Vec<u64>>> = None;
    for threads in [1, 2, 4] {
        let start = Instant::now();
        let routed = route_batch(&cases, threads);
        let elapsed = start.elapsed();
        println!(
            "{} boards on {threads} thread(s): {:.1} ms",
            cases.len(),
            elapsed.as_secs_f64() * 1e3
        );
        let bits: Vec<Vec<u64>> = routed.iter().map(|r| route_bits(&r.board)).collect();
        let expected = reference.get_or_insert_with(|| bits.clone());
        for ((case, got), want) in cases.iter().zip(&bits).zip(expected.iter()) {
            assert!(got == want, "{} differs on {threads} threads", case.name);
        }
    }
}
