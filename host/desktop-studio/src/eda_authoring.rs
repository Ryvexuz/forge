//! EDA board authoring (`W16-F`): atomic creation and editing of `.bspcb2`
//! [`EdaBoardDocument`]s.
//!
//! Supported operations:
//! - Create a new board document (`new_board`, `DesktopStudioApp::eda_new_board`)
//! - Add components, placements, nets, pin-to-net connections, keepout zones,
//!   and mounting holes
//! - Move, translate, and orthogonally rotate placements
//! - Clear stale routing (traces and vias) strictly on nets affected by a
//!   moved or rotated placement while preserving routing on unaffected nets
//! - Atomic pre-validation / staged rollback so invalid edits never mutate the
//!   board or session state
//! - Canonical `.bspcb2` round-trip fidelity verified on every committed edit

use std::collections::BTreeSet;

use eda_pcb::{
    FootprintPlacement, KeepoutZone, Layer, MountingHole, NetId, PadDef, PadLayers, PadShape,
    PinDirection, PinRef, SchematicComponent, SchematicNet, SchematicPin, compile_netlist,
};

use crate::DesktopStudioApp;
pub use crate::eda_board_doc::ClearedRouting;
use crate::eda_board_doc::{EdaBoardDocument, canonical_quarter_turns, quarter_turns_to_deg};

/// Per-app runtime authoring state tracked on [`DesktopStudioApp`].
#[derive(Debug, Default)]
pub(crate) struct State {
    edit_count: u64,
    last_edit_summary: Option<String>,
    last_cleared_routing: Option<ClearedRouting>,
    selected_refdes: Option<String>,
}

impl State {
    pub(crate) fn reset_session(&mut self) {
        self.last_cleared_routing = None;
        self.selected_refdes = None;
    }

    fn record_commit(
        &mut self,
        summary: String,
        cleared: Option<ClearedRouting>,
        selected: Option<String>,
    ) {
        self.edit_count = self.edit_count.saturating_add(1);
        self.last_edit_summary = Some(summary);
        if let Some(c) = cleared {
            self.last_cleared_routing = Some(c);
        }
        if let Some(refdes) = selected {
            self.selected_refdes = Some(refdes);
        }
    }
}

/// One atomic authoring edit against an [`EdaBoardDocument`].
#[derive(Debug, Clone, PartialEq)]
pub enum BoardEdit {
    AddComponent(SchematicComponent),
    AddPlacement(FootprintPlacement),
    AddComponentWithPlacement {
        component: SchematicComponent,
        placement: FootprintPlacement,
    },
    AddNet(SchematicNet),
    ConnectPinToNet {
        net_name: String,
        pin: PinRef,
    },
    MovePlacement {
        refdes: String,
        x_mm: f64,
        y_mm: f64,
    },
    TranslatePlacement {
        refdes: String,
        dx_mm: f64,
        dy_mm: f64,
    },
    RotatePlacement {
        refdes: String,
        rotation_deg: f64,
    },
    RotatePlacementBy {
        refdes: String,
        delta_deg: f64,
    },
    AddKeepout(KeepoutZone),
    AddMountingHole(MountingHole),
}

/// Summary returned after an authoring edit commits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditOutcome {
    pub summary: String,
    pub cleared_routing: ClearedRouting,
}

/// Creates a new, validated empty `.bspcb2` board document.
pub fn new_board(
    name: impl Into<String>,
    width_mm: f64,
    height_mm: f64,
) -> Result<EdaBoardDocument, String> {
    let doc = EdaBoardDocument::new(name, width_mm, height_mm)?;
    // Verify canonical .bspcb2 encoding succeeds immediately.
    let _ = doc.encode_bspcb2()?;
    Ok(doc)
}

/// Applies a single [`BoardEdit`] atomically to `doc`.
///
/// The edit is executed on a staged clone and verified for canonical `.bspcb2`
/// encodability before committing. On error, `doc` is guaranteed untouched.
pub fn apply_edit(doc: &mut EdaBoardDocument, edit: BoardEdit) -> Result<EditOutcome, String> {
    let mut staged = doc.clone();
    let outcome = apply_edit_inner(&mut staged, edit)?;
    let _ = staged.encode_bspcb2()?;
    *doc = staged;
    Ok(outcome)
}

/// Applies an ordered sequence of [`BoardEdit`]s as a single atomic transaction.
///
/// If any edit fails validation, all earlier edits in the batch are rolled back
/// and `doc` remains unchanged.
pub fn apply_edits(
    doc: &mut EdaBoardDocument,
    edits: &[BoardEdit],
) -> Result<Vec<EditOutcome>, String> {
    if edits.is_empty() {
        return Ok(Vec::new());
    }
    let mut staged = doc.clone();
    let mut outcomes = Vec::with_capacity(edits.len());
    for (idx, edit) in edits.iter().enumerate() {
        let outcome = apply_edit_inner(&mut staged, edit.clone())
            .map_err(|e| format!("edit #{}: {e}", idx + 1))?;
        outcomes.push(outcome);
    }
    let _ = staged.encode_bspcb2()?;
    *doc = staged;
    Ok(outcomes)
}

pub fn add_component(
    doc: &mut EdaBoardDocument,
    comp: SchematicComponent,
) -> Result<EditOutcome, String> {
    apply_edit(doc, BoardEdit::AddComponent(comp))
}

pub fn add_placement(
    doc: &mut EdaBoardDocument,
    placement: FootprintPlacement,
) -> Result<EditOutcome, String> {
    apply_edit(doc, BoardEdit::AddPlacement(placement))
}

pub fn add_component_with_placement(
    doc: &mut EdaBoardDocument,
    component: SchematicComponent,
    placement: FootprintPlacement,
) -> Result<EditOutcome, String> {
    apply_edit(
        doc,
        BoardEdit::AddComponentWithPlacement {
            component,
            placement,
        },
    )
}

pub fn add_net(doc: &mut EdaBoardDocument, net: SchematicNet) -> Result<EditOutcome, String> {
    apply_edit(doc, BoardEdit::AddNet(net))
}

pub fn connect_pin_to_net(
    doc: &mut EdaBoardDocument,
    net_name: &str,
    pin: PinRef,
) -> Result<EditOutcome, String> {
    apply_edit(
        doc,
        BoardEdit::ConnectPinToNet {
            net_name: net_name.to_string(),
            pin,
        },
    )
}

pub fn move_placement(
    doc: &mut EdaBoardDocument,
    refdes: &str,
    x_mm: f64,
    y_mm: f64,
) -> Result<EditOutcome, String> {
    apply_edit(
        doc,
        BoardEdit::MovePlacement {
            refdes: refdes.to_string(),
            x_mm,
            y_mm,
        },
    )
}

pub fn translate_placement(
    doc: &mut EdaBoardDocument,
    refdes: &str,
    dx_mm: f64,
    dy_mm: f64,
) -> Result<EditOutcome, String> {
    apply_edit(
        doc,
        BoardEdit::TranslatePlacement {
            refdes: refdes.to_string(),
            dx_mm,
            dy_mm,
        },
    )
}

pub fn rotate_placement(
    doc: &mut EdaBoardDocument,
    refdes: &str,
    rotation_deg: f64,
) -> Result<EditOutcome, String> {
    apply_edit(
        doc,
        BoardEdit::RotatePlacement {
            refdes: refdes.to_string(),
            rotation_deg,
        },
    )
}

pub fn rotate_placement_by(
    doc: &mut EdaBoardDocument,
    refdes: &str,
    delta_deg: f64,
) -> Result<EditOutcome, String> {
    apply_edit(
        doc,
        BoardEdit::RotatePlacementBy {
            refdes: refdes.to_string(),
            delta_deg,
        },
    )
}

pub fn add_keepout(
    doc: &mut EdaBoardDocument,
    keepout: KeepoutZone,
) -> Result<EditOutcome, String> {
    apply_edit(doc, BoardEdit::AddKeepout(keepout))
}

pub fn add_mounting_hole(
    doc: &mut EdaBoardDocument,
    hole: MountingHole,
) -> Result<EditOutcome, String> {
    apply_edit(doc, BoardEdit::AddMountingHole(hole))
}

/// Constructs a rectangular SMD pad on `side`.
pub fn smd_pad(
    pin: impl Into<String>,
    rel_x_mm: f64,
    rel_y_mm: f64,
    width_mm: f64,
    height_mm: f64,
    side: Layer,
) -> PadDef {
    let layers = match side {
        Layer::TopCopper => PadLayers::TopOnly,
        Layer::BottomCopper => PadLayers::BottomOnly,
    };
    PadDef {
        pin: pin.into(),
        rel_x_mm: normalize_zero(rel_x_mm),
        rel_y_mm: normalize_zero(rel_y_mm),
        shape: PadShape::Rect {
            width_mm,
            height_mm,
        },
        drill_mm: None,
        layers,
    }
}

/// Constructs a circular plated through-hole pad.
pub fn th_pad(
    pin: impl Into<String>,
    rel_x_mm: f64,
    rel_y_mm: f64,
    diameter_mm: f64,
    drill_mm: f64,
) -> PadDef {
    PadDef {
        pin: pin.into(),
        rel_x_mm: normalize_zero(rel_x_mm),
        rel_y_mm: normalize_zero(rel_y_mm),
        shape: PadShape::Circle { diameter_mm },
        drill_mm: Some(drill_mm),
        layers: PadLayers::ThroughHole,
    }
}

/// Generates DRC-friendly default pads matching a component's pins and footprint.
pub fn default_pads_for_component(
    comp: &SchematicComponent,
    side: Layer,
) -> Result<Vec<PadDef>, String> {
    if comp.pins.is_empty() {
        return Err(format!("component `{}` has no pins", comp.refdes));
    }
    let fp_upper = comp.footprint.to_ascii_uppercase();
    let n = comp.pins.len();

    if fp_upper.starts_with("HDR") || fp_upper.starts_with("CONN") || fp_upper.starts_with("TH") {
        let pitch = 3.0;
        let half = (n.saturating_sub(1) as f64) * pitch * 0.5;
        return Ok(comp
            .pins
            .iter()
            .enumerate()
            .map(|(i, pin)| {
                let y = half - (i as f64) * pitch;
                th_pad(&pin.name, 0.0, y, 1.5, 0.8)
            })
            .collect());
    }

    if n == 2 && matches!(fp_upper.as_str(), "0805" | "0603" | "1206" | "SMD2") {
        return Ok(vec![
            smd_pad(&comp.pins[0].name, -1.5, 0.0, 1.2, 1.3, side),
            smd_pad(&comp.pins[1].name, 1.5, 0.0, 1.2, 1.3, side),
        ]);
    }

    if n == 3 && matches!(fp_upper.as_str(), "SOT-223" | "SOT-23" | "TO-252") {
        return Ok(vec![
            smd_pad(&comp.pins[0].name, -2.5, 0.0, 1.2, 1.8, side),
            smd_pad(&comp.pins[1].name, 0.0, 0.0, 1.2, 1.8, side),
            smd_pad(&comp.pins[2].name, 2.5, 0.0, 1.2, 1.8, side),
        ]);
    }

    if n <= 4 {
        let pitch = 2.5;
        let half = (n.saturating_sub(1) as f64) * pitch * 0.5;
        return Ok(comp
            .pins
            .iter()
            .enumerate()
            .map(|(i, pin)| {
                let x = (i as f64) * pitch - half;
                smd_pad(&pin.name, x, 0.0, 1.2, 1.5, side)
            })
            .collect());
    }

    let top_count = n.div_ceil(2);
    let bot_count = n - top_count;
    let pitch = 3.0;
    let mut pads = Vec::with_capacity(n);
    for (i, pin) in comp.pins.iter().enumerate() {
        if i < top_count {
            let half = (top_count.saturating_sub(1) as f64) * pitch * 0.5;
            let x = (i as f64) * pitch - half;
            pads.push(smd_pad(&pin.name, x, 2.5, 1.0, 1.5, side));
        } else {
            let j = i - top_count;
            let half = (bot_count.saturating_sub(1) as f64) * pitch * 0.5;
            let x = (j as f64) * pitch - half;
            pads.push(smd_pad(&pin.name, x, -2.5, 1.0, 1.5, side));
        }
    }
    Ok(pads)
}

fn check_no_nul(value: &str, label: &str) -> Result<(), String> {
    if value.contains('\0') {
        return Err(format!("{label} cannot contain NUL bytes"));
    }
    Ok(())
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

fn apply_edit_inner(doc: &mut EdaBoardDocument, edit: BoardEdit) -> Result<EditOutcome, String> {
    match edit {
        BoardEdit::AddComponent(comp) => {
            apply_add_component(doc, comp)?;
            let last = doc
                .schematic
                .components
                .last()
                .expect("component was just added");
            Ok(EditOutcome {
                summary: format!(
                    "Added component {} ({}, {} pins)",
                    last.refdes,
                    last.footprint,
                    last.pins.len()
                ),
                cleared_routing: ClearedRouting::default(),
            })
        }
        BoardEdit::AddPlacement(placement) => {
            let refdes = placement.refdes.clone();
            let x = normalize_zero(placement.x_mm);
            let y = normalize_zero(placement.y_mm);
            let rot = quarter_turns_to_deg(canonical_quarter_turns(placement.rotation_deg)?);
            apply_add_placement(doc, placement)?;
            Ok(EditOutcome {
                summary: format!("Placed {refdes} at ({x:.2}, {y:.2}) rot={rot:.0}"),
                cleared_routing: ClearedRouting::default(),
            })
        }
        BoardEdit::AddComponentWithPlacement {
            component,
            placement,
        } => {
            if component.refdes != placement.refdes {
                return Err(format!(
                    "component refdes `{}` does not match placement refdes `{}`",
                    component.refdes, placement.refdes
                ));
            }
            let refdes = component.refdes.clone();
            let x = normalize_zero(placement.x_mm);
            let y = normalize_zero(placement.y_mm);
            let rot = quarter_turns_to_deg(canonical_quarter_turns(placement.rotation_deg)?);
            apply_add_component(doc, component)?;
            apply_add_placement(doc, placement)?;
            Ok(EditOutcome {
                summary: format!("Added and placed {refdes} at ({x:.2}, {y:.2}) rot={rot:.0}"),
                cleared_routing: ClearedRouting::default(),
            })
        }
        BoardEdit::AddNet(net) => {
            let name = net.name.clone();
            let pin_count = net.pins.len();
            apply_add_net(doc, net)?;
            Ok(EditOutcome {
                summary: format!("Added net {name} ({pin_count} pins)"),
                cleared_routing: ClearedRouting::default(),
            })
        }
        BoardEdit::ConnectPinToNet { net_name, pin } => {
            let pin_desc = format!("{}.{}", pin.refdes, pin.pin);
            let cleared = apply_connect_pin_to_net(doc, &net_name, pin)?;
            Ok(EditOutcome {
                summary: format!(
                    "Connected {pin_desc} to net {net_name} (cleared {} traces, {} vias)",
                    cleared.removed_traces, cleared.removed_vias
                ),
                cleared_routing: cleared,
            })
        }
        BoardEdit::MovePlacement { refdes, x_mm, y_mm } => {
            let cleared = doc.move_placement(&refdes, x_mm, y_mm)?;
            let pl = doc
                .placement(&refdes)
                .expect("placement exists after successful move");
            Ok(EditOutcome {
                summary: format!(
                    "Moved {refdes} to ({:.2}, {:.2}) (cleared {} traces, {} vias on {} net(s))",
                    pl.x_mm,
                    pl.y_mm,
                    cleared.removed_traces,
                    cleared.removed_vias,
                    cleared.affected_nets.len()
                ),
                cleared_routing: cleared,
            })
        }
        BoardEdit::TranslatePlacement {
            refdes,
            dx_mm,
            dy_mm,
        } => {
            if !dx_mm.is_finite() || !dy_mm.is_finite() {
                return Err("translation delta must be finite".into());
            }
            let Some(pl) = doc.placement(&refdes) else {
                return Err(format!("unknown placement `{refdes}`"));
            };
            let new_x = pl.x_mm + dx_mm;
            let new_y = pl.y_mm + dy_mm;
            let cleared = doc.move_placement(&refdes, new_x, new_y)?;
            let pl = doc
                .placement(&refdes)
                .expect("placement exists after successful translate");
            Ok(EditOutcome {
                summary: format!(
                    "Moved {refdes} to ({:.2}, {:.2}) (cleared {} traces, {} vias on {} net(s))",
                    pl.x_mm,
                    pl.y_mm,
                    cleared.removed_traces,
                    cleared.removed_vias,
                    cleared.affected_nets.len()
                ),
                cleared_routing: cleared,
            })
        }
        BoardEdit::RotatePlacement {
            refdes,
            rotation_deg,
        } => {
            let cleared = doc.rotate_placement(&refdes, rotation_deg)?;
            let pl = doc
                .placement(&refdes)
                .expect("placement exists after successful rotate");
            Ok(EditOutcome {
                summary: format!(
                    "Rotated {refdes} to {:.0} deg (cleared {} traces, {} vias on {} net(s))",
                    pl.rotation_deg,
                    cleared.removed_traces,
                    cleared.removed_vias,
                    cleared.affected_nets.len()
                ),
                cleared_routing: cleared,
            })
        }
        BoardEdit::RotatePlacementBy { refdes, delta_deg } => {
            let cleared = doc.rotate_placement_by(&refdes, delta_deg)?;
            let pl = doc
                .placement(&refdes)
                .expect("placement exists after successful rotate_by");
            Ok(EditOutcome {
                summary: format!(
                    "Rotated {refdes} to {:.0} deg (cleared {} traces, {} vias on {} net(s))",
                    pl.rotation_deg,
                    cleared.removed_traces,
                    cleared.removed_vias,
                    cleared.affected_nets.len()
                ),
                cleared_routing: cleared,
            })
        }
        BoardEdit::AddKeepout(mut keepout) => {
            keepout.min_x_mm = normalize_zero(keepout.min_x_mm);
            keepout.min_y_mm = normalize_zero(keepout.min_y_mm);
            keepout.max_x_mm = normalize_zero(keepout.max_x_mm);
            keepout.max_y_mm = normalize_zero(keepout.max_y_mm);
            doc.validate_keepout_in_bounds(&keepout)?;
            let layer_label = match keepout.layer {
                Some(Layer::TopCopper) => "top",
                Some(Layer::BottomCopper) => "bottom",
                None => "all",
            };
            let summary = format!(
                "Added keepout ({:.2}, {:.2})..({:.2}, {:.2}) layer={layer_label}",
                keepout.min_x_mm, keepout.min_y_mm, keepout.max_x_mm, keepout.max_y_mm
            );
            doc.add_keepout(keepout)?;
            Ok(EditOutcome {
                summary,
                cleared_routing: ClearedRouting::default(),
            })
        }
        BoardEdit::AddMountingHole(mut hole) => {
            hole.x_mm = normalize_zero(hole.x_mm);
            hole.y_mm = normalize_zero(hole.y_mm);
            hole.drill_mm = normalize_zero(hole.drill_mm);
            if !hole.x_mm.is_finite() || !hole.y_mm.is_finite() || !hole.drill_mm.is_finite() {
                return Err("mounting hole coordinates and drill must be finite".into());
            }
            if hole.drill_mm <= 0.0 {
                return Err("mounting hole drill_mm must be > 0".into());
            }
            let r = hole.drill_mm * 0.5;
            if hole.x_mm - r < 0.0
                || hole.y_mm - r < 0.0
                || hole.x_mm + r > doc.width_mm
                || hole.y_mm + r > doc.height_mm
            {
                return Err(format!(
                    "mounting hole at ({:.3}, {:.3}) d={:.3} extends outside board bounds {:.3}x{:.3} mm",
                    hole.x_mm, hole.y_mm, hole.drill_mm, doc.width_mm, doc.height_mm
                ));
            }
            let summary = format!(
                "Added mounting hole at ({:.2}, {:.2}) d={:.2} mm",
                hole.x_mm, hole.y_mm, hole.drill_mm
            );
            doc.add_mounting_hole(hole)?;
            Ok(EditOutcome {
                summary,
                cleared_routing: ClearedRouting::default(),
            })
        }
    }
}

fn apply_add_component(doc: &mut EdaBoardDocument, comp: SchematicComponent) -> Result<(), String> {
    check_no_nul(&comp.refdes, "component refdes")?;
    check_no_nul(&comp.footprint, "component footprint")?;
    check_no_nul(&comp.value, "component value")?;
    for pin in &comp.pins {
        check_no_nul(&pin.name, "component pin name")?;
    }
    if doc.placement(&comp.refdes).is_some() {
        return Err(format!(
            "placement `{}` already exists on the board",
            comp.refdes
        ));
    }
    doc.add_component(comp)?;
    doc.last_drc_report = None;
    Ok(())
}

fn apply_add_placement(
    doc: &mut EdaBoardDocument,
    mut placement: FootprintPlacement,
) -> Result<(), String> {
    check_no_nul(&placement.refdes, "placement refdes")?;
    if placement.refdes.trim().is_empty() {
        return Err("placement refdes cannot be empty".into());
    }
    let Some(comp) = doc.component(&placement.refdes) else {
        return Err(format!(
            "cannot place unknown component `{}` (add component to schematic first)",
            placement.refdes
        ));
    };
    if placement.pads.is_empty() {
        return Err(format!(
            "placement `{}` must have at least one pad",
            placement.refdes
        ));
    }

    let valid_pins: BTreeSet<&str> = comp.pins.iter().map(|p| p.name.as_str()).collect();
    let mut seen_pad_pins = BTreeSet::new();
    for pad in &mut placement.pads {
        check_no_nul(&pad.pin, "pad pin name")?;
        if pad.pin.trim().is_empty() {
            return Err(format!(
                "placement `{}` has pad with empty pin name",
                placement.refdes
            ));
        }
        if !valid_pins.contains(pad.pin.as_str()) {
            return Err(format!(
                "placement `{}` pad references unknown pin `{}`",
                placement.refdes, pad.pin
            ));
        }
        if !seen_pad_pins.insert(pad.pin.clone()) {
            return Err(format!(
                "placement `{}` has duplicate pad pin `{}`",
                placement.refdes, pad.pin
            ));
        }
        if pad.layers == PadLayers::ThroughHole {
            match pad.drill_mm {
                Some(d) if d.is_finite() && d > 0.0 => {}
                _ => {
                    return Err(format!(
                        "through-hole pad `{}.{}` requires positive finite drill_mm",
                        placement.refdes, pad.pin
                    ));
                }
            }
        }
        pad.rel_x_mm = normalize_zero(pad.rel_x_mm);
        pad.rel_y_mm = normalize_zero(pad.rel_y_mm);
    }

    placement.x_mm = normalize_zero(placement.x_mm);
    placement.y_mm = normalize_zero(placement.y_mm);
    let q = canonical_quarter_turns(placement.rotation_deg)?;
    placement.rotation_deg = quarter_turns_to_deg(q);

    doc.validate_placement_in_bounds(&placement)?;
    doc.add_placement(placement)?;
    Ok(())
}

fn apply_add_net(doc: &mut EdaBoardDocument, net: SchematicNet) -> Result<(), String> {
    check_no_nul(&net.name, "net name")?;
    for pr in &net.pins {
        check_no_nul(&pr.refdes, "net pin refdes")?;
        check_no_nul(&pr.pin, "net pin name")?;
    }
    if net.pins.len() < 2 {
        return Err(format!(
            "net `{}` must connect at least 2 pins (got {})",
            net.name,
            net.pins.len()
        ));
    }
    doc.add_net(net)?;
    refresh_netlist_if_valid(doc);
    doc.last_route_summary = None;
    doc.last_drc_report = None;
    Ok(())
}

fn apply_connect_pin_to_net(
    doc: &mut EdaBoardDocument,
    net_name: &str,
    pin: PinRef,
) -> Result<ClearedRouting, String> {
    check_no_nul(net_name, "net name")?;
    check_no_nul(&pin.refdes, "pin refdes")?;
    check_no_nul(&pin.pin, "pin name")?;

    let Some(net_idx) = doc.schematic.nets.iter().position(|n| n.name == net_name) else {
        return Err(format!("unknown net `{net_name}`"));
    };
    let pin_exists = doc
        .component(&pin.refdes)
        .is_some_and(|c| c.pins.iter().any(|p| p.name == pin.pin));
    if !pin_exists {
        return Err(format!("unknown pin `{}.{}`", pin.refdes, pin.pin));
    }
    for existing in &doc.schematic.nets {
        if existing.pins.contains(&pin) {
            return Err(format!(
                "pin `{}.{}` is already assigned to net `{}`",
                pin.refdes, pin.pin, existing.name
            ));
        }
    }

    let mut affected = BTreeSet::new();
    if let Some(entry) = doc.board.netlist.nets.iter().find(|n| n.name == net_name) {
        affected.insert(entry.id);
    } else if let Ok(id) = u32::try_from(net_idx) {
        affected.insert(NetId(id));
    }
    let cleared = doc.clear_routing_for_nets(&affected);

    doc.schematic.nets[net_idx].pins.push(pin);
    refresh_netlist_if_valid(doc);
    doc.last_route_summary = None;
    doc.last_drc_report = None;
    Ok(cleared)
}

fn refresh_netlist_if_valid(doc: &mut EdaBoardDocument) {
    if let Ok(netlist) = compile_netlist(&doc.schematic) {
        doc.board.netlist = netlist;
        doc.board.attach_schematic_metadata(&doc.schematic);
        doc.last_erc_passed = Some(true);
    } else {
        doc.last_erc_passed = None;
    }
}

impl DesktopStudioApp {
    /// Creates a new active `.bspcb2` board document atomically.
    /// If validation fails, any previously active board document is preserved.
    pub fn eda_new_board(
        &mut self,
        name: impl Into<String>,
        width_mm: f64,
        height_mm: f64,
    ) -> Result<String, String> {
        let doc = new_board(name, width_mm, height_mm)?;
        let summary = doc.summary_line();
        self.eda_board_doc = Some(doc);
        self.eda_authoring.reset_session();
        self.eda_authoring
            .record_commit(summary.clone(), None, None);
        self.mode_status = summary.clone();
        Ok(summary)
    }

    /// Applies one atomic [`BoardEdit`] to the active `.bspcb2` board document.
    pub fn eda_apply_edit(&mut self, edit: BoardEdit) -> Result<EditOutcome, String> {
        let selected = edit_target_refdes(&edit);
        let doc = self
            .eda_board_doc
            .as_mut()
            .ok_or("No active .bspcb2 board document")?;
        let outcome = apply_edit(doc, edit)?;
        let cleared = outcome
            .cleared_routing
            .had_cleared_copper()
            .then(|| outcome.cleared_routing.clone());
        self.eda_authoring
            .record_commit(outcome.summary.clone(), cleared, selected);
        self.mode_status = outcome.summary.clone();
        Ok(outcome)
    }

    /// Applies a batch of [`BoardEdit`]s as a single atomic transaction.
    pub fn eda_apply_edits(&mut self, edits: &[BoardEdit]) -> Result<Vec<EditOutcome>, String> {
        let doc = self
            .eda_board_doc
            .as_mut()
            .ok_or("No active .bspcb2 board document")?;
        let outcomes = apply_edits(doc, edits)?;
        if let Some(last) = outcomes.last() {
            let last_cleared = outcomes
                .iter()
                .rev()
                .find(|o| o.cleared_routing.had_cleared_copper())
                .map(|o| o.cleared_routing.clone());
            self.eda_authoring
                .record_commit(last.summary.clone(), last_cleared, None);
            self.mode_status = last.summary.clone();
        }
        Ok(outcomes)
    }

    pub fn eda_add_component(&mut self, comp: SchematicComponent) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::AddComponent(comp))
    }

    pub fn eda_add_placement(
        &mut self,
        placement: FootprintPlacement,
    ) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::AddPlacement(placement))
    }

    pub fn eda_add_component_with_placement(
        &mut self,
        component: SchematicComponent,
        placement: FootprintPlacement,
    ) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::AddComponentWithPlacement {
            component,
            placement,
        })
    }

    pub fn eda_add_net(&mut self, net: SchematicNet) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::AddNet(net))
    }

    pub fn eda_connect_pin_to_net(
        &mut self,
        net_name: &str,
        pin: PinRef,
    ) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::ConnectPinToNet {
            net_name: net_name.to_string(),
            pin,
        })
    }

    pub fn eda_move_placement(
        &mut self,
        refdes: &str,
        x_mm: f64,
        y_mm: f64,
    ) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::MovePlacement {
            refdes: refdes.to_string(),
            x_mm,
            y_mm,
        })
    }

    pub fn eda_translate_placement(
        &mut self,
        refdes: &str,
        dx_mm: f64,
        dy_mm: f64,
    ) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::TranslatePlacement {
            refdes: refdes.to_string(),
            dx_mm,
            dy_mm,
        })
    }

    pub fn eda_rotate_placement(
        &mut self,
        refdes: &str,
        rotation_deg: f64,
    ) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::RotatePlacement {
            refdes: refdes.to_string(),
            rotation_deg,
        })
    }

    pub fn eda_rotate_placement_by(
        &mut self,
        refdes: &str,
        delta_deg: f64,
    ) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::RotatePlacementBy {
            refdes: refdes.to_string(),
            delta_deg,
        })
    }

    pub fn eda_add_keepout(&mut self, keepout: KeepoutZone) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::AddKeepout(keepout))
    }

    pub fn eda_add_mounting_hole(&mut self, hole: MountingHole) -> Result<EditOutcome, String> {
        self.eda_apply_edit(BoardEdit::AddMountingHole(hole))
    }

    /// Number of committed EDA board authoring edits in this app session.
    pub fn eda_authoring_edit_count(&self) -> u64 {
        self.eda_authoring.edit_count
    }

    /// Routing invalidated by the most recent placement/net edit that cleared copper.
    pub fn eda_last_cleared_routing(&self) -> Option<&ClearedRouting> {
        self.eda_authoring.last_cleared_routing.as_ref()
    }
}

fn edit_target_refdes(edit: &BoardEdit) -> Option<String> {
    match edit {
        BoardEdit::AddComponent(c) => Some(c.refdes.clone()),
        BoardEdit::AddPlacement(p) => Some(p.refdes.clone()),
        BoardEdit::AddComponentWithPlacement { component, .. } => Some(component.refdes.clone()),
        BoardEdit::MovePlacement { refdes, .. }
        | BoardEdit::TranslatePlacement { refdes, .. }
        | BoardEdit::RotatePlacement { refdes, .. }
        | BoardEdit::RotatePlacementBy { refdes, .. } => Some(refdes.clone()),
        BoardEdit::AddNet(_)
        | BoardEdit::ConnectPinToNet { .. }
        | BoardEdit::AddKeepout(_)
        | BoardEdit::AddMountingHole(_) => None,
    }
}

/// Dispatches W16-F authoring script commands forwarded from `eda_project.rs`.
/// Returns `None` if `words[0]` is not an authoring command.
pub(crate) fn try_handle_eda_doc_command(
    app: &mut DesktopStudioApp,
    words: &[&str],
) -> Option<Result<String, String>> {
    let cmd = *words.first()?;
    match cmd {
        "eda_doc_new" => Some(cmd_new(app, &words[1..])),
        "eda_doc_add_comp" => Some(cmd_add_comp(app, &words[1..])),
        "eda_doc_add_net" => Some(cmd_add_net(app, &words[1..])),
        "eda_doc_connect_pin" => Some(cmd_connect_pin(app, &words[1..])),
        "eda_doc_place" => Some(cmd_place(app, &words[1..])),
        "eda_doc_move" => Some(cmd_move(app, &words[1..])),
        "eda_doc_translate" => Some(cmd_translate(app, &words[1..])),
        "eda_doc_rotate" => Some(cmd_rotate(app, &words[1..])),
        "eda_doc_rotate_by" => Some(cmd_rotate_by(app, &words[1..])),
        "eda_doc_keepout" => Some(cmd_keepout(app, &words[1..])),
        "eda_doc_mounting_hole" => Some(cmd_mounting_hole(app, &words[1..])),
        _ => None,
    }
}

fn parse_arg_f64(raw: &str, name: &str) -> Result<f64, String> {
    let v: f64 = raw.parse().map_err(|_| format!("invalid {name} `{raw}`"))?;
    if !v.is_finite() {
        return Err(format!("{name} must be finite, got `{raw}`"));
    }
    Ok(v)
}

fn parse_pin_spec(raw: &str) -> Result<SchematicPin, String> {
    let (name, dir_str) = match raw.split_once(':') {
        Some((n, d)) => (n, Some(d)),
        None => (raw, None),
    };
    if name.trim().is_empty() {
        return Err(format!("invalid pin specification `{raw}`"));
    }
    let direction = match dir_str {
        None => PinDirection::Passive,
        Some(d) => match d.to_ascii_uppercase().as_str() {
            "IN" | "INPUT" => PinDirection::Input,
            "OUT" | "OUTPUT" => PinDirection::Output,
            "BIDIR" | "BIDIRECTIONAL" => PinDirection::Bidirectional,
            "PWR_IN" | "POWER_IN" => PinDirection::PowerIn,
            "PWR_OUT" | "POWER_OUT" => PinDirection::PowerOut,
            "PASSIVE" => PinDirection::Passive,
            _ => return Err(format!("unknown pin direction `{d}` in `{raw}`")),
        },
    };
    Ok(SchematicPin {
        name: name.to_string(),
        direction,
    })
}

fn parse_pin_ref(raw: &str) -> Result<PinRef, String> {
    let Some((refdes, pin)) = raw.split_once('.') else {
        return Err(format!("expected <refdes.pin>, got `{raw}`"));
    };
    if refdes.trim().is_empty() || pin.trim().is_empty() {
        return Err(format!("expected <refdes.pin>, got `{raw}`"));
    }
    Ok(PinRef::new(refdes, pin))
}

fn parse_side(raw: &str) -> Result<Layer, String> {
    match raw.to_ascii_lowercase().as_str() {
        "top" => Ok(Layer::TopCopper),
        "bottom" | "bot" => Ok(Layer::BottomCopper),
        _ => Err(format!("expected top or bottom, got `{raw}`")),
    }
}

fn parse_keepout_layer(raw: &str) -> Result<Option<Layer>, String> {
    match raw.to_ascii_lowercase().as_str() {
        "all" => Ok(None),
        "top" => Ok(Some(Layer::TopCopper)),
        "bottom" | "bot" => Ok(Some(Layer::BottomCopper)),
        _ => Err(format!("expected top, bottom, or all, got `{raw}`")),
    }
}

fn cmd_new(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let [name, w, h] = args else {
        return Err("usage: eda_doc_new <name> <width_mm> <height_mm>".into());
    };
    let width_mm = parse_arg_f64(w, "width_mm")?;
    let height_mm = parse_arg_f64(h, "height_mm")?;
    app.eda_new_board(*name, width_mm, height_mm)
}

fn cmd_add_comp(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    if args.len() < 4 {
        return Err(
            "usage: eda_doc_add_comp <refdes> <footprint> <value> <pin[:dir]> [pin[:dir]...]"
                .into(),
        );
    }
    let refdes = args[0].to_string();
    let footprint = args[1].to_string();
    let value = args[2].to_string();
    let mut pins = Vec::with_capacity(args.len() - 3);
    for &spec in &args[3..] {
        pins.push(parse_pin_spec(spec)?);
    }
    let outcome = app.eda_add_component(SchematicComponent {
        refdes,
        footprint,
        value,
        pins,
    })?;
    Ok(outcome.summary)
}

fn cmd_add_net(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    if args.len() < 3 {
        return Err(
            "usage: eda_doc_add_net <net_name> <refdes.pin> <refdes.pin> [refdes.pin...]".into(),
        );
    }
    let name = args[0].to_string();
    let mut pins = Vec::with_capacity(args.len() - 1);
    for &raw in &args[1..] {
        pins.push(parse_pin_ref(raw)?);
    }
    let outcome = app.eda_add_net(SchematicNet { name, pins })?;
    Ok(outcome.summary)
}

fn cmd_connect_pin(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let [net_name, pin_raw] = args else {
        return Err("usage: eda_doc_connect_pin <net_name> <refdes.pin>".into());
    };
    let pin = parse_pin_ref(pin_raw)?;
    let outcome = app.eda_connect_pin_to_net(net_name, pin)?;
    Ok(outcome.summary)
}

fn cmd_place(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let [refdes, x, y, rot, side] = args else {
        return Err(
            "usage: eda_doc_place <refdes> <x_mm> <y_mm> <rotation_deg> <top|bottom>".into(),
        );
    };
    let x_mm = parse_arg_f64(x, "x_mm")?;
    let y_mm = parse_arg_f64(y, "y_mm")?;
    let rotation_deg = parse_arg_f64(rot, "rotation_deg")?;
    let side = parse_side(side)?;
    let pads = {
        let doc = app
            .eda_board_doc
            .as_ref()
            .ok_or("No active .bspcb2 board document")?;
        let comp = doc
            .component(refdes)
            .ok_or_else(|| format!("cannot place unknown component `{refdes}`"))?;
        default_pads_for_component(comp, side)?
    };
    let outcome = app.eda_add_placement(FootprintPlacement {
        refdes: (*refdes).to_string(),
        x_mm,
        y_mm,
        rotation_deg,
        side,
        pads,
    })?;
    Ok(outcome.summary)
}

fn cmd_move(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let [refdes, x, y] = args else {
        return Err("usage: eda_doc_move <refdes> <x_mm> <y_mm>".into());
    };
    let x_mm = parse_arg_f64(x, "x_mm")?;
    let y_mm = parse_arg_f64(y, "y_mm")?;
    let outcome = app.eda_move_placement(refdes, x_mm, y_mm)?;
    Ok(outcome.summary)
}

fn cmd_translate(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let [refdes, dx, dy] = args else {
        return Err("usage: eda_doc_translate <refdes> <dx_mm> <dy_mm>".into());
    };
    let dx_mm = parse_arg_f64(dx, "dx_mm")?;
    let dy_mm = parse_arg_f64(dy, "dy_mm")?;
    let outcome = app.eda_translate_placement(refdes, dx_mm, dy_mm)?;
    Ok(outcome.summary)
}

fn cmd_rotate(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let [refdes, rot] = args else {
        return Err("usage: eda_doc_rotate <refdes> <rotation_deg>".into());
    };
    let rotation_deg = parse_arg_f64(rot, "rotation_deg")?;
    let outcome = app.eda_rotate_placement(refdes, rotation_deg)?;
    Ok(outcome.summary)
}

fn cmd_rotate_by(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let [refdes, delta] = args else {
        return Err("usage: eda_doc_rotate_by <refdes> <delta_deg>".into());
    };
    let delta_deg = parse_arg_f64(delta, "delta_deg")?;
    let outcome = app.eda_rotate_placement_by(refdes, delta_deg)?;
    Ok(outcome.summary)
}

fn cmd_keepout(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let (x0, y0, x1, y1, layer) = match args {
        [x0, y0, x1, y1] => (*x0, *y0, *x1, *y1, None),
        [x0, y0, x1, y1, ly] => (*x0, *y0, *x1, *y1, parse_keepout_layer(ly)?),
        _ => {
            return Err(
                "usage: eda_doc_keepout <min_x> <min_y> <max_x> <max_y> [top|bottom|all]".into(),
            );
        }
    };
    let outcome = app.eda_add_keepout(KeepoutZone {
        min_x_mm: parse_arg_f64(x0, "min_x")?,
        min_y_mm: parse_arg_f64(y0, "min_y")?,
        max_x_mm: parse_arg_f64(x1, "max_x")?,
        max_y_mm: parse_arg_f64(y1, "max_y")?,
        layer,
    })?;
    Ok(outcome.summary)
}

fn cmd_mounting_hole(app: &mut DesktopStudioApp, args: &[&str]) -> Result<String, String> {
    let [x, y, drill] = args else {
        return Err("usage: eda_doc_mounting_hole <x_mm> <y_mm> <drill_mm>".into());
    };
    let outcome = app.eda_add_mounting_hole(MountingHole {
        x_mm: parse_arg_f64(x, "x_mm")?,
        y_mm: parse_arg_f64(y, "y_mm")?,
        drill_mm: parse_arg_f64(drill, "drill_mm")?,
    })?;
    Ok(outcome.summary)
}
