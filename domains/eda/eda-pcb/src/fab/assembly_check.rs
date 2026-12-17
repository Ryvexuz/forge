use std::collections::BTreeMap;

use super::{component_pad_aabb, layer_side_label, parse_csv_line, resolve_component_meta};
use crate::board::{PcbBoard, ResolvedPad};
use crate::error::EdaError;
use crate::schematic::Schematic;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssemblyVerificationReport {
    /// Number of BOM groups before expanding the designator lists.
    pub bom_rows: usize,
    /// Number of individual placements verified.
    pub centroid_rows: usize,
}

/// Checks the assembly CSVs against each other and the source design, in any row order.
/// Metadata comes from the schematic, then the board, then the exporter's pad-count
/// fallback. Coordinates and rotation must match the exported precision (4 and 1 decimals).
/// This is independent of [`super::verify_fab_package`] and does not run DRC.
pub fn verify_assembly_csvs(
    board: &PcbBoard,
    schematic: Option<&Schematic>,
    bom_csv: &str,
    centroid_csv: &str,
) -> Result<AssemblyVerificationReport, EdaError> {
    let bom = rows::<5>(
        "bom.csv",
        bom_csv,
        "Designators,Quantity,Footprint,Value,Layer",
    )?;
    let centroids = rows::<7>(
        "centroid.csv",
        centroid_csv,
        "Designator,Footprint,Value,Mid X (mm),Mid Y (mm),Rotation (deg),Layer",
    )?;

    let mut groups = BTreeMap::new();
    for row @ [names, quantity, ..] in &bom {
        let count = names.split_whitespace().count();
        if count == 0 || quantity.parse::<usize>().ok() != Some(count) {
            return Err(mismatch(format!(
                "bom.csv {names}: invalid quantity {quantity:?} for {count} designators"
            )));
        }
        for name in names.split_whitespace() {
            if groups.insert(name, row).is_some() {
                return Err(mismatch(format!("bom.csv: duplicate designator {name}")));
            }
        }
    }
    let mut placements = BTreeMap::new();
    for row @ [name, ..] in &centroids {
        if placements.insert(name.as_str(), row).is_some() {
            return Err(mismatch(format!(
                "centroid.csv: duplicate designator {name}"
            )));
        }
    }

    let pads = board.resolved_pads()?;
    let mut by_component: BTreeMap<&str, Vec<&ResolvedPad>> = BTreeMap::new();
    for pad in &pads {
        by_component
            .entry(&pad.pin_ref.refdes)
            .or_default()
            .push(pad);
    }
    for placement in &board.placements {
        let name = placement.refdes.as_str();
        let [names, _, bom_fp, bom_value, bom_side] = groups
            .remove(name)
            .ok_or_else(|| mismatch(format!("bom.csv: missing designator {name}")))?;
        let [_, fp, value, x, y, rotation, side] = placements
            .remove(name)
            .ok_or_else(|| mismatch(format!("centroid.csv: missing designator {name}")))?;
        let (expected_fp, expected_value) = resolve_component_meta(board, schematic, placement);
        for (field, expected, group, individual) in [
            ("footprint", expected_fp.as_str(), bom_fp, fp),
            ("value", expected_value.as_str(), bom_value, value),
            ("side", layer_side_label(placement.side), bom_side, side),
        ] {
            if group != expected || individual != expected {
                return Err(mismatch(format!(
                    "{name} {field}: expected {expected:?}, bom.csv [{names}] has {group:?}, centroid.csv has {individual:?}"
                )));
            }
        }

        let [mid_x, mid_y] = match by_component.get(name) {
            Some(pads) => {
                let (min, max) = component_pad_aabb(placement, pads);
                [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5]
            }
            None => [placement.x_mm, placement.y_mm],
        };
        for (field, expected, actual) in [
            ("Mid X", format!("{mid_x:.4}"), x),
            ("Mid Y", format!("{mid_y:.4}"), y),
            (
                "rotation",
                format!("{:.1}", placement.rotation_deg),
                rotation,
            ),
        ] {
            // Round only the source, using the exporter's decimal formatting. Equivalent
            // numeric spellings in the file are fine, but non-finite values never match.
            let number = actual.parse::<f64>().ok().filter(|n| n.is_finite());
            if number.is_none() || number != expected.parse::<f64>().ok() {
                return Err(mismatch(format!(
                    "centroid.csv {name} {field}: expected {expected}, got {actual:?}"
                )));
            }
        }
    }
    if let Some(name) = groups.keys().next() {
        return Err(mismatch(format!("bom.csv: unexpected designator {name}")));
    }
    if let Some(name) = placements.keys().next() {
        return Err(mismatch(format!(
            "centroid.csv: unexpected designator {name}"
        )));
    }
    Ok(AssemblyVerificationReport {
        bom_rows: bom.len(),
        centroid_rows: centroids.len(),
    })
}

fn mismatch(detail: String) -> EdaError {
    EdaError::RoundTripMismatch { detail }
}

fn rows<const N: usize>(
    file: &str,
    text: &str,
    header: &str,
) -> Result<Vec<[String; N]>, EdaError> {
    // The exporter quotes embedded newlines. A doubled quote toggles twice,
    // leaving the record boundary unchanged for the existing field parser.
    let mut quoted = false;
    let mut records = text
        .split_terminator(|ch| {
            if ch == '"' {
                quoted = !quoted;
            }
            ch == '\n' && !quoted
        })
        .map(|record| record.strip_suffix('\r').unwrap_or(record));
    if records.next() != Some(header) {
        return Err(mismatch(format!("expected {file} header {header:?}")));
    }
    records
        .filter(|record| !record.trim().is_empty())
        .map(|record| {
            let fields = parse_csv_line(record)?;
            fields.try_into().map_err(|fields: Vec<String>| {
                mismatch(format!(
                    "{file} row has {} columns, expected {N}",
                    fields.len()
                ))
            })
        })
        .collect()
}
