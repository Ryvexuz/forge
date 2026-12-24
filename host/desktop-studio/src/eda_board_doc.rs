//! Full multi-component PCB board document (`.bspcb2`) wrapping real `eda_pcb`
//! schematic, netlist compilation, placement, routing, DRC, and Gerber X2 fab export.
//!
//! Coexists additively alongside the legacy `BSPCB1` 16x10 continuity coupon in
//! `eda_project.rs`.

use asset_db::sha256_hex;
use eda_pcb::{
    ComponentMetadata, DesignRules, DrcReport, FabPackage, FabPackageOptions,
    FabPackageVerificationReport, FootprintPlacement, KeepoutZone, Layer, MountingHole, NetId,
    Netlist, NetlistEntry, PadDef, PadLayers, PadShape, PcbBoard, PinDirection, PinRef,
    RouteSummary, RouterOptions, Schematic, SchematicComponent, SchematicNet, SchematicPin,
    TraceSegment, Via, compile_netlist, export_fab_package, parse_excellon, parse_gerber_rs274x,
    route_board, run_drc, run_erc, verify_fab_package,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{Read, Write};
use std::path::Path;

pub const BSPCB2_MAGIC: &str = "BSPCB2 BOARD_MM";
pub const FAB_MANIFEST_HEADER: &str = "BSPCB2-FAB-1 mm";
const MAX_BSPCB2_BYTES: u64 = 8 * 1024 * 1024;
const MAX_BUNDLE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const FAB_VERIFY_TOL_MM: f64 = 1e-3;

pub const FAB_BUNDLE_BOARD_FILE: &str = "board.bspcb2";
pub const FAB_BUNDLE_MANIFEST_FILE: &str = "manifest.txt";
pub const FAB_BUNDLE_GTL: &str = "top_copper.gtl";
pub const FAB_BUNDLE_GBL: &str = "bottom_copper.gbl";
pub const FAB_BUNDLE_GTS: &str = "top_mask.gts";
pub const FAB_BUNDLE_GBS: &str = "bottom_mask.gbs";
pub const FAB_BUNDLE_GTO: &str = "top_silk.gto";
pub const FAB_BUNDLE_GBO: &str = "bottom_silk.gbo";
pub const FAB_BUNDLE_GTP: &str = "top_paste.gtp";
pub const FAB_BUNDLE_GBP: &str = "bottom_paste.gbp";
pub const FAB_BUNDLE_GKO: &str = "board_outline.gko";
pub const FAB_BUNDLE_PTH_DRL: &str = "drills_pth.drl";
pub const FAB_BUNDLE_NPTH_DRL: &str = "drills_npth.drl";
pub const FAB_BUNDLE_BOM_CSV: &str = "bom.csv";
pub const FAB_BUNDLE_CENTROID_CSV: &str = "centroid.csv";

#[derive(Debug, Clone, PartialEq)]
pub struct FabBundleExportResult {
    pub bundle_files: Vec<String>,
    pub manifest_sha256: String,
    pub verification: FabPackageVerificationReport,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FabBundleVerification {
    pub board_name: String,
    pub verified_files: usize,
    pub manifest_sha256: String,
    pub drc_violations: usize,
    pub fab_report: FabPackageVerificationReport,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClearedRouting {
    pub affected_nets: Vec<String>,
    pub affected_net_ids: Vec<NetId>,
    pub removed_traces: usize,
    pub removed_vias: usize,
}

impl ClearedRouting {
    pub fn had_cleared_copper(&self) -> bool {
        self.removed_traces > 0 || self.removed_vias > 0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdaBoardDocument {
    pub name: String,
    pub width_mm: f64,
    pub height_mm: f64,
    pub schematic: Schematic,
    pub board: PcbBoard,
    pub rules: DesignRules,
    pub router_options: RouterOptions,
    pub fab_options: FabPackageOptions,
    pub last_erc_passed: Option<bool>,
    pub last_route_summary: Option<RouteSummary>,
    pub last_drc_report: Option<DrcReport>,
}

impl EdaBoardDocument {
    pub fn new(name: impl Into<String>, width_mm: f64, height_mm: f64) -> Result<Self, String> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err("board name cannot be empty".into());
        }
        if name.contains('\0') {
            return Err("board name cannot contain NUL bytes".into());
        }
        let width_mm = normalize_zero(width_mm);
        let height_mm = normalize_zero(height_mm);
        let empty_netlist = Netlist {
            nets: Vec::new(),
            pin_to_net: BTreeMap::new(),
        };
        let board = PcbBoard::new(width_mm, height_mm, empty_netlist).map_err(err_str)?;
        Ok(Self {
            name,
            width_mm,
            height_mm,
            schematic: Schematic::new(),
            board,
            rules: DesignRules::fab_ready(),
            router_options: RouterOptions::default(),
            fab_options: FabPackageOptions::default(),
            last_erc_passed: None,
            last_route_summary: None,
            last_drc_report: None,
        })
    }

    pub fn component(&self, refdes: &str) -> Option<&SchematicComponent> {
        self.schematic
            .components
            .iter()
            .find(|c| c.refdes == refdes)
    }

    pub fn net(&self, name: &str) -> Option<&SchematicNet> {
        self.schematic.nets.iter().find(|n| n.name == name)
    }

    pub fn placement(&self, refdes: &str) -> Option<&FootprintPlacement> {
        self.board.placements.iter().find(|p| p.refdes == refdes)
    }

    /// Returns all `NetId`s connected to any pin of `refdes`.
    pub fn affected_net_ids_for_component(&self, refdes: &str) -> BTreeSet<NetId> {
        let mut net_ids = BTreeSet::new();
        for (pin_ref, &net_id) in &self.board.netlist.pin_to_net {
            if pin_ref.refdes == refdes {
                net_ids.insert(net_id);
            }
        }
        for net in &self.board.netlist.nets {
            if net.pins.iter().any(|p| p.refdes == refdes) {
                net_ids.insert(net.id);
            }
        }
        if self.board.netlist.nets.is_empty() {
            for (idx, net) in self.schematic.nets.iter().enumerate() {
                if net.pins.iter().any(|p| p.refdes == refdes)
                    && let Ok(id) = u32::try_from(idx)
                {
                    net_ids.insert(NetId(id));
                }
            }
        }
        net_ids
    }

    /// Removes all trace segments and vias belonging to any net in `net_ids`,
    /// preserving routing on all unaffected nets.
    pub fn clear_routing_for_nets(&mut self, net_ids: &BTreeSet<NetId>) -> ClearedRouting {
        if net_ids.is_empty() {
            return ClearedRouting::default();
        }
        let affected_net_ids: Vec<NetId> = net_ids.iter().copied().collect();
        let mut affected_nets = Vec::with_capacity(affected_net_ids.len());
        for &id in &affected_net_ids {
            if let Some(entry) = self.board.netlist.nets.iter().find(|n| n.id == id) {
                affected_nets.push(entry.name.clone());
            } else if let Some(net) = self.schematic.nets.get(id.0 as usize) {
                affected_nets.push(net.name.clone());
            }
        }

        let traces_before = self.board.traces.len();
        self.board.traces.retain(|t| !net_ids.contains(&t.net_id));
        let removed_traces = traces_before - self.board.traces.len();

        let vias_before = self.board.vias.len();
        self.board.vias.retain(|v| !net_ids.contains(&v.net_id));
        let removed_vias = vias_before - self.board.vias.len();

        if removed_traces > 0 || removed_vias > 0 {
            self.last_route_summary = None;
            self.last_drc_report = None;
        }

        ClearedRouting {
            affected_nets,
            affected_net_ids,
            removed_traces,
            removed_vias,
        }
    }

    /// Validates that a placement's origin, orthogonal rotation, pad geometry,
    /// and all resolved pad bounding boxes lie within `[0, width_mm] x [0, height_mm]`.
    pub fn validate_placement_in_bounds(
        &self,
        placement: &FootprintPlacement,
    ) -> Result<(), String> {
        const BOUNDS_EPS: f64 = 1e-9;
        if !placement.x_mm.is_finite() || !placement.y_mm.is_finite() {
            return Err(format!(
                "placement `{}` coordinates must be finite",
                placement.refdes
            ));
        }
        if placement.x_mm < -BOUNDS_EPS
            || placement.x_mm > self.width_mm + BOUNDS_EPS
            || placement.y_mm < -BOUNDS_EPS
            || placement.y_mm > self.height_mm + BOUNDS_EPS
        {
            return Err(format!(
                "placement `{}` origin ({:.3}, {:.3}) is outside board bounds (0..={:.3}, 0..={:.3})",
                placement.refdes, placement.x_mm, placement.y_mm, self.width_mm, self.height_mm
            ));
        }
        let quarter_turns = canonical_quarter_turns(placement.rotation_deg)?;
        for pad in &placement.pads {
            if !pad.rel_x_mm.is_finite() || !pad.rel_y_mm.is_finite() {
                return Err(format!(
                    "pad `{}.{}` offset must be finite",
                    placement.refdes, pad.pin
                ));
            }
            let (hx, hy) = pad_half_extents(pad.shape, quarter_turns).map_err(|e| {
                format!("pad `{}.{}` invalid shape: {e}", placement.refdes, pad.pin)
            })?;
            if let Some(drill) = pad.drill_mm
                && (!drill.is_finite() || drill <= 0.0)
            {
                return Err(format!(
                    "pad `{}.{}` drill must be finite and > 0",
                    placement.refdes, pad.pin
                ));
            }
            let (dx, dy) = rotate_pad_offset(pad.rel_x_mm, pad.rel_y_mm, quarter_turns);
            let cx = placement.x_mm + dx;
            let cy = placement.y_mm + dy;
            if !cx.is_finite() || !cy.is_finite() {
                return Err(format!(
                    "pad `{}.{}` resolved position is non-finite",
                    placement.refdes, pad.pin
                ));
            }
            if cx - hx < -BOUNDS_EPS
                || cy - hy < -BOUNDS_EPS
                || cx + hx > self.width_mm + BOUNDS_EPS
                || cy + hy > self.height_mm + BOUNDS_EPS
            {
                return Err(format!(
                    "pad `{}.{}` at ({:.3}, {:.3}) extends outside board bounds {:.3}x{:.3} mm",
                    placement.refdes, pad.pin, cx, cy, self.width_mm, self.height_mm
                ));
            }
        }
        Ok(())
    }

    /// Validates that a keepout zone has finite ordered bounds inside the board outline.
    pub fn validate_keepout_in_bounds(&self, keepout: &KeepoutZone) -> Result<(), String> {
        if !keepout.min_x_mm.is_finite()
            || !keepout.min_y_mm.is_finite()
            || !keepout.max_x_mm.is_finite()
            || !keepout.max_y_mm.is_finite()
        {
            return Err("keepout coordinates must be finite".into());
        }
        if keepout.min_x_mm >= keepout.max_x_mm || keepout.min_y_mm >= keepout.max_y_mm {
            return Err("keepout zone must satisfy min_x < max_x and min_y < max_y".into());
        }
        if keepout.min_x_mm < 0.0
            || keepout.min_y_mm < 0.0
            || keepout.max_x_mm > self.width_mm
            || keepout.max_y_mm > self.height_mm
        {
            return Err(format!(
                "keepout ({:.3}, {:.3})..({:.3}, {:.3}) extends outside board bounds {:.3}x{:.3} mm",
                keepout.min_x_mm,
                keepout.min_y_mm,
                keepout.max_x_mm,
                keepout.max_y_mm,
                self.width_mm,
                self.height_mm
            ));
        }
        Ok(())
    }

    /// Moves an existing placement to `(x_mm, y_mm)` atomically.
    /// When the placement moves, stale routing (traces and vias) on all nets
    /// connected to `refdes` is cleared while unaffected nets remain intact.
    pub fn move_placement(
        &mut self,
        refdes: &str,
        x_mm: f64,
        y_mm: f64,
    ) -> Result<ClearedRouting, String> {
        let Some(idx) = self
            .board
            .placements
            .iter()
            .position(|p| p.refdes == refdes)
        else {
            return Err(format!("unknown placement `{refdes}`"));
        };
        let x_mm = normalize_zero(x_mm);
        let y_mm = normalize_zero(y_mm);
        let mut candidate = self.board.placements[idx].clone();
        let moved = (candidate.x_mm - x_mm).abs() > 1e-12 || (candidate.y_mm - y_mm).abs() > 1e-12;
        candidate.x_mm = x_mm;
        candidate.y_mm = y_mm;
        self.validate_placement_in_bounds(&candidate)?;

        self.board.placements[idx] = candidate;
        if moved {
            let affected = self.affected_net_ids_for_component(refdes);
            let cleared = self.clear_routing_for_nets(&affected);
            self.last_route_summary = None;
            self.last_drc_report = None;
            Ok(cleared)
        } else {
            Ok(ClearedRouting::default())
        }
    }

    /// Sets an existing placement's orthogonal rotation (`0`, `90`, `180`, or `270` deg)
    /// atomically. When the rotation changes, stale routing on all nets connected to
    /// `refdes` is cleared while unaffected nets remain intact.
    pub fn rotate_placement(
        &mut self,
        refdes: &str,
        rotation_deg: f64,
    ) -> Result<ClearedRouting, String> {
        let Some(idx) = self
            .board
            .placements
            .iter()
            .position(|p| p.refdes == refdes)
        else {
            return Err(format!("unknown placement `{refdes}`"));
        };
        let new_q = canonical_quarter_turns(rotation_deg)?;
        let old_q = canonical_quarter_turns(self.board.placements[idx].rotation_deg)?;
        let canonical_deg = quarter_turns_to_deg(new_q);
        let mut candidate = self.board.placements[idx].clone();
        candidate.rotation_deg = canonical_deg;
        self.validate_placement_in_bounds(&candidate)?;

        self.board.placements[idx] = candidate;
        if old_q != new_q {
            let affected = self.affected_net_ids_for_component(refdes);
            let cleared = self.clear_routing_for_nets(&affected);
            self.last_route_summary = None;
            self.last_drc_report = None;
            Ok(cleared)
        } else {
            Ok(ClearedRouting::default())
        }
    }

    /// Rotates an existing placement by `delta_deg` (must be a finite multiple of 90 deg),
    /// normalizing into `{0, 90, 180, 270}` and clearing stale routing on affected nets.
    pub fn rotate_placement_by(
        &mut self,
        refdes: &str,
        delta_deg: f64,
    ) -> Result<ClearedRouting, String> {
        let Some(pl) = self.placement(refdes) else {
            return Err(format!("unknown placement `{refdes}`"));
        };
        let old_q = canonical_quarter_turns(pl.rotation_deg)?;
        let delta_q = canonical_delta_quarter_turns(delta_deg)?;
        let new_q = (i64::from(old_q) + delta_q).rem_euclid(4) as u8;
        self.rotate_placement(refdes, quarter_turns_to_deg(new_q))
    }

    pub fn add_component(&mut self, comp: SchematicComponent) -> Result<(), String> {
        let refdes = comp.refdes.clone();
        let footprint = comp.footprint.clone();
        let value = comp.value.clone();
        self.schematic.add_component(comp).map_err(err_str)?;
        self.board.set_component_metadata(refdes, footprint, value);
        self.last_erc_passed = None;
        Ok(())
    }

    pub fn add_net(&mut self, net: SchematicNet) -> Result<(), String> {
        self.schematic.add_net(net).map_err(err_str)?;
        self.last_erc_passed = None;
        Ok(())
    }

    pub fn run_erc(&mut self) -> Result<(), String> {
        match run_erc(&self.schematic) {
            Ok(()) => {
                self.last_erc_passed = Some(true);
                Ok(())
            }
            Err(e) => {
                self.last_erc_passed = Some(false);
                self.last_drc_report = None;
                Err(e.to_string())
            }
        }
    }

    fn checked_schematic_netlist(&mut self) -> Result<Netlist, String> {
        let netlist = compile_netlist(&self.schematic).map_err(|e| {
            self.last_erc_passed = Some(false);
            self.last_drc_report = None;
            e.to_string()
        })?;
        self.last_erc_passed = Some(true);
        Ok(netlist)
    }

    pub fn compile_netlist(&mut self) -> Result<Netlist, String> {
        let netlist = self.checked_schematic_netlist()?;
        self.board.netlist = netlist.clone();
        self.board.attach_schematic_metadata(&self.schematic);
        Ok(netlist)
    }

    /// Synchronizes `self.board.netlist` from `self.schematic` using one consistent rule
    /// across both authoring edits and `.bspcb2` decoding:
    /// - Empty schematic nets => empty board netlist, `last_erc_passed = None`.
    /// - ERC-passing schematic => compiled netlist, `last_erc_passed = Some(true)`.
    /// - ERC-failing schematic => structural netlist built with the exact same `NetId(idx)`
    ///   indexing as `compile_netlist` so existing copper net IDs stay valid across edits
    ///   and save/reopen, with `last_erc_passed = Some(false)`.
    pub(crate) fn sync_netlist_from_schematic(&mut self) -> Result<(), String> {
        if self.schematic.nets.is_empty() {
            self.board.netlist = Netlist {
                nets: Vec::new(),
                pin_to_net: BTreeMap::new(),
            };
            self.last_erc_passed = None;
            return Ok(());
        }

        match compile_netlist(&self.schematic) {
            Ok(netlist) => {
                self.board.netlist = netlist;
                self.last_erc_passed = Some(true);
                Ok(())
            }
            Err(_) => {
                self.board.netlist = build_structural_netlist(&self.schematic)?;
                self.last_erc_passed = Some(false);
                Ok(())
            }
        }
    }

    pub fn add_placement(&mut self, placement: FootprintPlacement) -> Result<(), String> {
        self.board.add_placement(placement).map_err(err_str)?;
        self.last_drc_report = None;
        Ok(())
    }

    pub fn add_keepout(&mut self, keepout: KeepoutZone) -> Result<(), String> {
        self.board.add_keepout(keepout).map_err(err_str)?;
        self.last_drc_report = None;
        Ok(())
    }

    pub fn add_mounting_hole(&mut self, hole: MountingHole) -> Result<(), String> {
        self.board.add_mounting_hole(hole).map_err(err_str)?;
        self.last_drc_report = None;
        Ok(())
    }

    pub fn clear_routing(&mut self) {
        self.board.traces.clear();
        self.board.vias.clear();
        self.last_route_summary = None;
        self.last_drc_report = None;
    }

    pub fn route(&mut self) -> Result<RouteSummary, String> {
        // The router deliberately leaves partial traces and vias for diagnostics
        // on failure. Stage netlist compilation too: it updates ERC and metadata.
        let mut candidate = self.clone();
        candidate.compile_netlist()?;
        let summary =
            route_board(&mut candidate.board, &candidate.router_options).map_err(err_str)?;
        candidate.last_route_summary = Some(summary.clone());
        candidate.last_drc_report = None;
        *self = candidate;
        Ok(summary)
    }

    pub fn run_drc(&mut self) -> Result<DrcReport, String> {
        if self.schematic.components.is_empty() && self.schematic.nets.is_empty() {
            self.board.netlist = Netlist {
                nets: Vec::new(),
                pin_to_net: BTreeMap::new(),
            };
        } else if let Err(erc_err) = self.compile_netlist() {
            let _ = self.sync_netlist_from_schematic();
            self.last_erc_passed = Some(false);
            self.last_drc_report = None;
            return Err(format!("DRC blocked: schematic ERC failed: {erc_err}"));
        }
        let report = run_drc(&self.board, &self.rules).map_err(err_str)?;
        self.last_drc_report = Some(report.clone());
        Ok(report)
    }

    /// Ensures ERC passes, board netlist matches the schematic, and DRC passes with 0 violations.
    pub fn validate_for_fab(&mut self) -> Result<DrcReport, String> {
        // Compare against the live ownership index before any synchronization.
        // Explicit compile, route and DRC actions can rebuild it.
        let expected_netlist = self.checked_schematic_netlist()?;
        if self.board.netlist != expected_netlist {
            self.last_drc_report = None;
            return Err("board netlist is out of sync with schematic".into());
        }
        self.board.attach_schematic_metadata(&self.schematic);
        let fab_rules = self.rules.clone().with_orphan_trace_check(true);
        let report = run_drc(&self.board, &fab_rules).map_err(err_str)?;
        self.last_drc_report = Some(report.clone());
        if !report.passed || !report.violations.is_empty() {
            let preview: Vec<String> = report
                .violations
                .iter()
                .take(5)
                .map(|v| format!("[{:?}] {}", v.kind, v.detail))
                .collect();
            return Err(format!(
                "fab export blocked by {} DRC violation(s): {}",
                report.violations.len(),
                preview.join("; ")
            ));
        }
        Ok(report)
    }

    /// Generates and round-trip verifies the in-memory `FabPackage`.
    pub fn build_verified_fab_package(
        &mut self,
    ) -> Result<(FabPackage, FabPackageVerificationReport), String> {
        self.validate_for_fab()?;
        let fab_rules = self.rules.clone().with_orphan_trace_check(true);
        let package = export_fab_package(
            &self.board,
            Some(&self.schematic),
            &fab_rules,
            &self.fab_options,
        )
        .map_err(err_str)?;
        let report =
            verify_fab_package(&self.board, &package, &self.fab_options, FAB_VERIFY_TOL_MM)
                .map_err(err_str)?;
        Ok((package, report))
    }

    /// Exports a complete verified fabrication bundle to a new directory `dir`,
    /// including all Gerber X2 layers, PTH+NPTH Excellon drills, BOM/Centroid CSVs,
    /// `board.bspcb2`, and SHA-256 `manifest.txt`.
    pub fn export_fab_bundle(&mut self, dir: &Path) -> Result<FabBundleExportResult, String> {
        let (package, verification) = self.build_verified_fab_package()?;
        let board_bspcb2 = self.encode_bspcb2()?;

        let mut files: Vec<(&'static str, String)> = vec![
            (FAB_BUNDLE_BOARD_FILE, board_bspcb2),
            (FAB_BUNDLE_GTL, package.top_copper_gtl),
            (FAB_BUNDLE_GBL, package.bottom_copper_gbl),
            (FAB_BUNDLE_GTS, package.top_solder_mask_gts),
            (FAB_BUNDLE_GBS, package.bottom_solder_mask_gbs),
            (FAB_BUNDLE_GTO, package.top_silkscreen_gto),
            (FAB_BUNDLE_GBO, package.bottom_silkscreen_gbo),
            (FAB_BUNDLE_GTP, package.top_solder_paste_gtp),
            (FAB_BUNDLE_GBP, package.bottom_solder_paste_gbp),
            (FAB_BUNDLE_GKO, package.board_outline_gko),
            (FAB_BUNDLE_PTH_DRL, package.pth_drill_excellon),
            (FAB_BUNDLE_NPTH_DRL, package.npth_drill_excellon),
            (FAB_BUNDLE_BOM_CSV, package.bom_csv),
            (FAB_BUNDLE_CENTROID_CSV, package.centroid_csv),
        ];

        let mut manifest = String::new();
        manifest.push_str(FAB_MANIFEST_HEADER);
        manifest.push('\n');
        for (name, content) in &files {
            let _ = writeln!(manifest, "{}  {name}", sha256_hex(content.as_bytes()));
        }
        let manifest_sha256 = sha256_hex(manifest.as_bytes());
        files.push((FAB_BUNDLE_MANIFEST_FILE, manifest));

        fs::create_dir(dir).map_err(|e| format!("Choose a new bundle directory: {e}"))?;
        let mut written_names = Vec::with_capacity(files.len());
        for (name, content) in &files {
            write_new_file(&dir.join(name), content)?;
            written_names.push((*name).to_string());
        }

        Ok(FabBundleExportResult {
            bundle_files: written_names,
            manifest_sha256,
            verification,
        })
    }

    pub fn encode_bspcb2(&self) -> Result<String, String> {
        if self.name.trim().is_empty() {
            return Err("board name cannot be empty".into());
        }
        let mut body = String::new();
        body.push_str(BSPCB2_MAGIC);
        body.push('\n');
        let _ = writeln!(
            body,
            "META\t{}\t{}\t{}",
            escape_field(&self.name),
            fmt_f64(self.width_mm)?,
            fmt_f64(self.height_mm)?
        );
        let _ = writeln!(
            body,
            "RULES\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            fmt_f64(self.rules.min_trace_width_mm)?,
            fmt_f64(self.rules.min_clearance_mm)?,
            fmt_f64(self.rules.min_drill_mm)?,
            fmt_f64(self.rules.min_annular_ring_mm)?,
            fmt_f64(self.rules.min_drill_to_copper_mm)?,
            fmt_f64(self.rules.min_drill_to_drill_mm)?,
            fmt_f64(self.rules.min_edge_clearance_mm)?,
            if self.rules.check_orphan_traces {
                "1"
            } else {
                "0"
            }
        );
        let _ = writeln!(
            body,
            "ROUTER\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            fmt_f64(self.router_options.grid_pitch_mm)?,
            fmt_f64(self.router_options.trace_width_mm)?,
            fmt_f64(self.router_options.clearance_mm)?,
            fmt_f64(self.router_options.via_pad_mm)?,
            fmt_f64(self.router_options.via_drill_mm)?,
            fmt_f64(self.router_options.via_cost)?,
            fmt_f64(self.router_options.bend_cost)?,
            if self.router_options.octilinear {
                "1"
            } else {
                "0"
            },
            self.router_options.max_ripup_passes
        );
        let _ = writeln!(
            body,
            "FABOPT\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            fmt_f64(self.fab_options.solder_mask_expansion_mm)?,
            fmt_f64(self.fab_options.min_solder_mask_bridge_mm)?,
            if self.fab_options.enforce_mask_bridge {
                "1"
            } else {
                "0"
            },
            if self.fab_options.tent_vias { "1" } else { "0" },
            fmt_f64(self.fab_options.solder_paste_margin_mm)?,
            fmt_f64(self.fab_options.silk_stroke_width_mm)?,
            fmt_f64(self.fab_options.silk_text_height_mm)?,
            fmt_f64(self.fab_options.silk_to_mask_clearance_mm)?,
            fmt_f64(self.fab_options.outline_width_mm)?
        );

        for comp in &self.schematic.components {
            let _ = writeln!(
                body,
                "COMP\t{}\t{}\t{}",
                escape_field(&comp.refdes),
                escape_field(&comp.footprint),
                escape_field(&comp.value)
            );
            for pin in &comp.pins {
                let _ = writeln!(
                    body,
                    "CPIN\t{}\t{}\t{}",
                    escape_field(&comp.refdes),
                    escape_field(&pin.name),
                    pin_dir_str(pin.direction)
                );
            }
        }

        for net in &self.schematic.nets {
            let _ = writeln!(body, "NET\t{}", escape_field(&net.name));
            for pr in &net.pins {
                let _ = writeln!(
                    body,
                    "NPIN\t{}\t{}\t{}",
                    escape_field(&net.name),
                    escape_field(&pr.refdes),
                    escape_field(&pr.pin)
                );
            }
        }

        for (refdes, meta) in &self.board.component_metadata {
            let _ = writeln!(
                body,
                "CMETA\t{}\t{}\t{}",
                escape_field(refdes),
                escape_field(&meta.footprint),
                escape_field(&meta.value)
            );
        }

        for pl in &self.board.placements {
            let _ = writeln!(
                body,
                "PLACE\t{}\t{}\t{}\t{}\t{}",
                escape_field(&pl.refdes),
                fmt_f64(pl.x_mm)?,
                fmt_f64(pl.y_mm)?,
                fmt_f64(pl.rotation_deg)?,
                layer_str(pl.side)
            );
            for pad in &pl.pads {
                let (shape_tag, d1, d2) = match pad.shape {
                    PadShape::Circle { diameter_mm } => ("C", fmt_f64(diameter_mm)?, "0".into()),
                    PadShape::Rect {
                        width_mm,
                        height_mm,
                    } => ("R", fmt_f64(width_mm)?, fmt_f64(height_mm)?),
                    PadShape::Oblong {
                        width_mm,
                        height_mm,
                    } => ("O", fmt_f64(width_mm)?, fmt_f64(height_mm)?),
                };
                let drill_str = match pad.drill_mm {
                    Some(d) => fmt_f64(d)?,
                    None => "NONE".to_string(),
                };
                let _ = writeln!(
                    body,
                    "PAD\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    escape_field(&pl.refdes),
                    escape_field(&pad.pin),
                    fmt_f64(pad.rel_x_mm)?,
                    fmt_f64(pad.rel_y_mm)?,
                    shape_tag,
                    d1,
                    d2,
                    drill_str,
                    pad_layers_str(pad.layers)
                );
            }
        }

        for ko in &self.board.keepouts {
            let layer_s = match ko.layer {
                Some(l) => layer_str(l),
                None => "ALL",
            };
            let _ = writeln!(
                body,
                "KEEPOUT\t{}\t{}\t{}\t{}\t{}",
                fmt_f64(ko.min_x_mm)?,
                fmt_f64(ko.min_y_mm)?,
                fmt_f64(ko.max_x_mm)?,
                fmt_f64(ko.max_y_mm)?,
                layer_s
            );
        }

        for hole in &self.board.mounting_holes {
            let _ = writeln!(
                body,
                "NPTH\t{}\t{}\t{}",
                fmt_f64(hole.x_mm)?,
                fmt_f64(hole.y_mm)?,
                fmt_f64(hole.drill_mm)?
            );
        }

        for tr in &self.board.traces {
            let _ = writeln!(
                body,
                "TRACE\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                tr.net_id.0,
                layer_str(tr.layer),
                fmt_f64(tr.start[0])?,
                fmt_f64(tr.start[1])?,
                fmt_f64(tr.end[0])?,
                fmt_f64(tr.end[1])?,
                fmt_f64(tr.width_mm)?
            );
        }

        for via in &self.board.vias {
            let _ = writeln!(
                body,
                "VIA\t{}\t{}\t{}\t{}\t{}",
                via.net_id.0,
                fmt_f64(via.x_mm)?,
                fmt_f64(via.y_mm)?,
                fmt_f64(via.pad_diameter_mm)?,
                fmt_f64(via.drill_mm)?
            );
        }

        let digest = sha256_hex(body.as_bytes());
        Ok(format!("{body}SHA256\t{digest}\n"))
    }

    pub fn decode_bspcb2(text: &str) -> Result<Self, String> {
        let mut lines: Vec<&str> = text.split('\n').collect();
        if lines.last() == Some(&"") {
            lines.pop();
        }
        if lines.len() < 3 || lines[0] != BSPCB2_MAGIC {
            return Err("Unknown .bspcb2 board format".into());
        }
        let footer = *lines.last().ok_or("Missing .bspcb2 checksum line")?;
        let expected_hash = footer
            .strip_prefix("SHA256\t")
            .ok_or("Missing SHA256 checksum line in .bspcb2")?;
        let body_end = text
            .rfind("SHA256\t")
            .ok_or("Missing SHA256 marker in .bspcb2")?;
        let body_slice = &text[..body_end];
        let actual_hash = sha256_hex(body_slice.as_bytes());
        if actual_hash != expected_hash {
            return Err(format!(
                "Board .bspcb2 checksum mismatch (expected {expected_hash}, computed {actual_hash})"
            ));
        }

        let mut name: Option<String> = None;
        let mut width_mm: Option<f64> = None;
        let mut height_mm: Option<f64> = None;
        let mut rules = DesignRules::fab_ready();
        let mut router_options = RouterOptions::default();
        let mut fab_options = FabPackageOptions::default();
        let mut comp_order: Vec<String> = Vec::new();
        let mut comps: BTreeMap<String, SchematicComponent> = BTreeMap::new();
        let mut net_order: Vec<String> = Vec::new();
        let mut nets: BTreeMap<String, SchematicNet> = BTreeMap::new();
        let mut cmeta: BTreeMap<String, ComponentMetadata> = BTreeMap::new();
        let mut place_order: Vec<String> = Vec::new();
        let mut placements: BTreeMap<String, FootprintPlacement> = BTreeMap::new();
        let mut keepouts: Vec<KeepoutZone> = Vec::new();
        let mut mounting_holes: Vec<MountingHole> = Vec::new();
        let mut traces: Vec<TraceSegment> = Vec::new();
        let mut vias: Vec<Via> = Vec::new();

        for (idx, line) in lines[1..lines.len() - 1].iter().enumerate() {
            let line_no = idx + 2;
            let cols: Vec<&str> = line.split('\t').collect();
            match cols.as_slice() {
                ["META", n, w, h] => {
                    name = Some(unescape_field(n)?);
                    width_mm = Some(parse_f64(w, line_no)?);
                    height_mm = Some(parse_f64(h, line_no)?);
                }
                ["RULES", tw, cl, dr, ar, d2c, d2d, ec, orphan] => {
                    rules = DesignRules {
                        min_trace_width_mm: parse_f64(tw, line_no)?,
                        min_clearance_mm: parse_f64(cl, line_no)?,
                        min_drill_mm: parse_f64(dr, line_no)?,
                        min_annular_ring_mm: parse_f64(ar, line_no)?,
                        min_drill_to_copper_mm: parse_f64(d2c, line_no)?,
                        min_drill_to_drill_mm: parse_f64(d2d, line_no)?,
                        min_edge_clearance_mm: parse_f64(ec, line_no)?,
                        check_orphan_traces: parse_bool01(orphan, line_no)?,
                    };
                }
                ["ROUTER", gp, tw, cl, vp, vd, vc, bc, oct, rip] => {
                    router_options = RouterOptions {
                        grid_pitch_mm: parse_f64(gp, line_no)?,
                        trace_width_mm: parse_f64(tw, line_no)?,
                        clearance_mm: parse_f64(cl, line_no)?,
                        via_pad_mm: parse_f64(vp, line_no)?,
                        via_drill_mm: parse_f64(vd, line_no)?,
                        via_cost: parse_f64(vc, line_no)?,
                        bend_cost: parse_f64(bc, line_no)?,
                        octilinear: parse_bool01(oct, line_no)?,
                        max_ripup_passes: rip
                            .parse()
                            .map_err(|_| format!("line {line_no}: invalid max_ripup_passes"))?,
                    };
                }
                ["FABOPT", exp, br, enf, tent, paste, sw, th, s2m, ow] => {
                    fab_options = FabPackageOptions {
                        solder_mask_expansion_mm: parse_f64(exp, line_no)?,
                        min_solder_mask_bridge_mm: parse_f64(br, line_no)?,
                        enforce_mask_bridge: parse_bool01(enf, line_no)?,
                        tent_vias: parse_bool01(tent, line_no)?,
                        solder_paste_margin_mm: parse_f64(paste, line_no)?,
                        silk_stroke_width_mm: parse_f64(sw, line_no)?,
                        silk_text_height_mm: parse_f64(th, line_no)?,
                        silk_to_mask_clearance_mm: parse_f64(s2m, line_no)?,
                        outline_width_mm: parse_f64(ow, line_no)?,
                    };
                }
                ["COMP", refdes, fp, val] => {
                    let r = unescape_field(refdes)?;
                    if comps.contains_key(&r) {
                        return Err(format!("line {line_no}: duplicate component `{r}`"));
                    }
                    comp_order.push(r.clone());
                    comps.insert(
                        r.clone(),
                        SchematicComponent {
                            refdes: r,
                            footprint: unescape_field(fp)?,
                            value: unescape_field(val)?,
                            pins: Vec::new(),
                        },
                    );
                }
                ["CPIN", refdes, pin_name, dir] => {
                    let r = unescape_field(refdes)?;
                    let comp = comps.get_mut(&r).ok_or_else(|| {
                        format!("line {line_no}: CPIN for unknown component `{r}`")
                    })?;
                    comp.pins.push(SchematicPin {
                        name: unescape_field(pin_name)?,
                        direction: parse_pin_dir(dir, line_no)?,
                    });
                }
                ["NET", net_name] => {
                    let nn = unescape_field(net_name)?;
                    if nets.contains_key(&nn) {
                        return Err(format!("line {line_no}: duplicate net `{nn}`"));
                    }
                    net_order.push(nn.clone());
                    nets.insert(
                        nn.clone(),
                        SchematicNet {
                            name: nn,
                            pins: Vec::new(),
                        },
                    );
                }
                ["NPIN", net_name, refdes, pin] => {
                    let nn = unescape_field(net_name)?;
                    let net = nets
                        .get_mut(&nn)
                        .ok_or_else(|| format!("line {line_no}: NPIN for unknown net `{nn}`"))?;
                    net.pins
                        .push(PinRef::new(unescape_field(refdes)?, unescape_field(pin)?));
                }
                ["CMETA", refdes, fp, val] => {
                    cmeta.insert(
                        unescape_field(refdes)?,
                        ComponentMetadata {
                            footprint: unescape_field(fp)?,
                            value: unescape_field(val)?,
                        },
                    );
                }
                ["PLACE", refdes, x, y, rot, side] => {
                    let r = unescape_field(refdes)?;
                    if placements.contains_key(&r) {
                        return Err(format!("line {line_no}: duplicate placement `{r}`"));
                    }
                    place_order.push(r.clone());
                    placements.insert(
                        r.clone(),
                        FootprintPlacement {
                            refdes: r,
                            x_mm: parse_f64(x, line_no)?,
                            y_mm: parse_f64(y, line_no)?,
                            rotation_deg: parse_f64(rot, line_no)?,
                            side: parse_layer(side, line_no)?,
                            pads: Vec::new(),
                        },
                    );
                }
                ["PAD", refdes, pin, rx, ry, st, d1, d2, drill, pl] => {
                    let r = unescape_field(refdes)?;
                    let placement = placements.get_mut(&r).ok_or_else(|| {
                        format!("line {line_no}: PAD for unknown placement `{r}`")
                    })?;
                    let shape = match *st {
                        "C" => PadShape::Circle {
                            diameter_mm: parse_f64(d1, line_no)?,
                        },
                        "R" => PadShape::Rect {
                            width_mm: parse_f64(d1, line_no)?,
                            height_mm: parse_f64(d2, line_no)?,
                        },
                        "O" => PadShape::Oblong {
                            width_mm: parse_f64(d1, line_no)?,
                            height_mm: parse_f64(d2, line_no)?,
                        },
                        other => {
                            return Err(format!("line {line_no}: unknown pad shape `{other}`"));
                        }
                    };
                    let drill_mm = if *drill == "NONE" {
                        None
                    } else {
                        Some(parse_f64(drill, line_no)?)
                    };
                    placement.pads.push(PadDef {
                        pin: unescape_field(pin)?,
                        rel_x_mm: parse_f64(rx, line_no)?,
                        rel_y_mm: parse_f64(ry, line_no)?,
                        shape,
                        drill_mm,
                        layers: parse_pad_layers(pl, line_no)?,
                    });
                }
                ["KEEPOUT", x0, y0, x1, y1, ly] => {
                    let layer = if *ly == "ALL" {
                        None
                    } else {
                        Some(parse_layer(ly, line_no)?)
                    };
                    keepouts.push(KeepoutZone {
                        min_x_mm: parse_f64(x0, line_no)?,
                        min_y_mm: parse_f64(y0, line_no)?,
                        max_x_mm: parse_f64(x1, line_no)?,
                        max_y_mm: parse_f64(y1, line_no)?,
                        layer,
                    });
                }
                ["NPTH", x, y, drill] => {
                    mounting_holes.push(MountingHole {
                        x_mm: parse_f64(x, line_no)?,
                        y_mm: parse_f64(y, line_no)?,
                        drill_mm: parse_f64(drill, line_no)?,
                    });
                }
                ["TRACE", nid, ly, x0, y0, x1, y1, w] => {
                    traces.push(TraceSegment {
                        net_id: NetId(
                            nid.parse()
                                .map_err(|_| format!("line {line_no}: invalid trace net_id"))?,
                        ),
                        layer: parse_layer(ly, line_no)?,
                        start: [parse_f64(x0, line_no)?, parse_f64(y0, line_no)?],
                        end: [parse_f64(x1, line_no)?, parse_f64(y1, line_no)?],
                        width_mm: parse_f64(w, line_no)?,
                    });
                }
                ["VIA", nid, x, y, pd, dr] => {
                    vias.push(Via {
                        net_id: NetId(
                            nid.parse()
                                .map_err(|_| format!("line {line_no}: invalid via net_id"))?,
                        ),
                        x_mm: parse_f64(x, line_no)?,
                        y_mm: parse_f64(y, line_no)?,
                        pad_diameter_mm: parse_f64(pd, line_no)?,
                        drill_mm: parse_f64(dr, line_no)?,
                    });
                }
                _ => {
                    return Err(format!(
                        "line {line_no}: unrecognized .bspcb2 record `{line}`"
                    ));
                }
            }
        }

        let name = name.ok_or("Missing META record in .bspcb2")?;
        let width_mm = width_mm.ok_or("Missing board width in .bspcb2")?;
        let height_mm = height_mm.ok_or("Missing board height in .bspcb2")?;

        let mut doc = Self::new(name, width_mm, height_mm)?;
        doc.rules = rules;
        doc.router_options = router_options;
        doc.fab_options = fab_options;

        for refdes in comp_order {
            if let Some(comp) = comps.remove(&refdes) {
                doc.schematic.add_component(comp).map_err(err_str)?;
            }
        }
        for net_name in net_order {
            if let Some(net) = nets.remove(&net_name) {
                doc.schematic.add_net(net).map_err(err_str)?;
            }
        }
        doc.sync_netlist_from_schematic()?;
        doc.board.component_metadata = cmeta;
        for refdes in place_order {
            if let Some(pl) = placements.remove(&refdes) {
                doc.board.add_placement(pl).map_err(err_str)?;
            }
        }
        for ko in keepouts {
            doc.board.add_keepout(ko).map_err(err_str)?;
        }
        for hole in mounting_holes {
            doc.board.add_mounting_hole(hole).map_err(err_str)?;
        }
        doc.board.traces = traces;
        doc.board.vias = vias;
        doc.board.resolved_pads().map_err(err_str)?;

        if doc.encode_bspcb2()? != text {
            return Err("Board .bspcb2 canonical encoding mismatch".into());
        }

        Ok(doc)
    }

    pub fn save_new(&self, path: &Path) -> Result<(), String> {
        let encoded = self.encode_bspcb2()?;
        write_new_file(path, &encoded)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        let meta = fs::symlink_metadata(path).map_err(err_str)?;
        if !meta.is_file() {
            return Err(format!(
                "Expected a regular .bspcb2 file: {}",
                path.display()
            ));
        }
        if meta.len() > MAX_BSPCB2_BYTES {
            return Err(format!(
                ".bspcb2 file exceeds max size ({} > {MAX_BSPCB2_BYTES} bytes)",
                meta.len()
            ));
        }
        fs::File::open(path)
            .map_err(err_str)?
            .take(MAX_BSPCB2_BYTES + 1)
            .read_to_string(&mut text)
            .map_err(err_str)?;
        Self::decode_bspcb2(&text)
    }

    pub fn revision_sha256(&self) -> Result<String, String> {
        Ok(sha256_hex(self.encode_bspcb2()?.as_bytes()))
    }

    pub fn summary_line(&self) -> String {
        let erc = match self.last_erc_passed {
            Some(true) => "ok",
            Some(false) => "err",
            None => "unchecked",
        };
        let drc = match &self.last_drc_report {
            Some(r) => format!("{}", r.violations.len()),
            None => "unchecked".to_string(),
        };
        let rev = self
            .revision_sha256()
            .map(|h| h[..12].to_string())
            .unwrap_or_else(|_| "invalid".to_string());
        format!(
            "BSPCB2 name={} size={:.1}x{:.1}mm comps={} nets={} placements={} traces={} vias={} npth={} erc={} drc={} sha256={}",
            self.name,
            self.width_mm,
            self.height_mm,
            self.schematic.components.len(),
            self.schematic.nets.len(),
            self.board.placements.len(),
            self.board.traces.len(),
            self.board.vias.len(),
            self.board.mounting_holes.len(),
            erc,
            drc,
            rev
        )
    }

    /// Builds a real 6-component, 7-net LDO regulator + I2C sensor + status LED reference board
    /// with both SMD (top & bottom) and through-hole footprints plus 4 M3 NPTH mounting holes.
    ///
    /// Components (6):
    /// - `J1` (`HDR-1x4`, TH 2.54 mm header): VIN, GND, SDA, SCL
    /// - `U1` (`SOT-223`, AMS1117-3.3 LDO): VIN, GND, VOUT
    /// - `C1` (`0805`, 10uF bottom-side decoupling cap): 1, 2
    /// - `U2` (`SOIC-6`, TMP102-CTRL sensor/MCU): VDD, GND, SDA, SCL, STAT
    /// - `R1` (`0805`, 330R LED ballast resistor): 1, 2
    /// - `D1` (`0805`, LED_GREEN status indicator): A, K
    ///
    /// Nets (7): `VIN_5V`, `VCC_3V3`, `GND`, `I2C_SDA`, `I2C_SCL`, `LED_DRV`, `LED_ANODE`.
    pub fn reference_regulator_sensor_board() -> Result<Self, String> {
        let mut doc = Self::new("sensor_ldo_rev1", 60.0, 40.0)?;
        doc.router_options = RouterOptions {
            grid_pitch_mm: 0.50,
            trace_width_mm: 0.25,
            clearance_mm: 0.20,
            via_pad_mm: 0.60,
            via_drill_mm: 0.30,
            via_cost: 4.0,
            bend_cost: 0.15,
            octilinear: true,
            max_ripup_passes: 8,
        };

        doc.add_component(SchematicComponent {
            refdes: "J1".to_string(),
            footprint: "HDR-1x4".to_string(),
            value: "CONN_4P".to_string(),
            pins: vec![
                SchematicPin {
                    name: "VIN".to_string(),
                    direction: PinDirection::PowerOut,
                },
                SchematicPin {
                    name: "GND".to_string(),
                    direction: PinDirection::Passive,
                },
                SchematicPin {
                    name: "SDA".to_string(),
                    direction: PinDirection::Bidirectional,
                },
                SchematicPin {
                    name: "SCL".to_string(),
                    direction: PinDirection::Output,
                },
            ],
        })?;

        doc.add_component(SchematicComponent {
            refdes: "U1".to_string(),
            footprint: "SOT-223".to_string(),
            value: "AMS1117-3.3".to_string(),
            pins: vec![
                SchematicPin {
                    name: "VIN".to_string(),
                    direction: PinDirection::PowerIn,
                },
                SchematicPin {
                    name: "GND".to_string(),
                    direction: PinDirection::Passive,
                },
                SchematicPin {
                    name: "VOUT".to_string(),
                    direction: PinDirection::PowerOut,
                },
            ],
        })?;

        doc.add_component(SchematicComponent {
            refdes: "C1".to_string(),
            footprint: "0805".to_string(),
            value: "10uF".to_string(),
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

        doc.add_component(SchematicComponent {
            refdes: "U2".to_string(),
            footprint: "SOIC-6".to_string(),
            value: "TMP102-CTRL".to_string(),
            pins: vec![
                SchematicPin {
                    name: "VDD".to_string(),
                    direction: PinDirection::PowerIn,
                },
                SchematicPin {
                    name: "GND".to_string(),
                    direction: PinDirection::Passive,
                },
                SchematicPin {
                    name: "SDA".to_string(),
                    direction: PinDirection::Bidirectional,
                },
                SchematicPin {
                    name: "SCL".to_string(),
                    direction: PinDirection::Input,
                },
                SchematicPin {
                    name: "STAT".to_string(),
                    direction: PinDirection::Output,
                },
            ],
        })?;

        doc.add_component(SchematicComponent {
            refdes: "R1".to_string(),
            footprint: "0805".to_string(),
            value: "330R".to_string(),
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

        doc.add_component(SchematicComponent {
            refdes: "D1".to_string(),
            footprint: "0805".to_string(),
            value: "LED_GREEN".to_string(),
            pins: vec![
                SchematicPin {
                    name: "A".to_string(),
                    direction: PinDirection::Passive,
                },
                SchematicPin {
                    name: "K".to_string(),
                    direction: PinDirection::Passive,
                },
            ],
        })?;

        doc.add_net(SchematicNet {
            name: "VIN_5V".to_string(),
            pins: vec![PinRef::new("J1", "VIN"), PinRef::new("U1", "VIN")],
        })?;
        doc.add_net(SchematicNet {
            name: "VCC_3V3".to_string(),
            pins: vec![
                PinRef::new("U1", "VOUT"),
                PinRef::new("C1", "1"),
                PinRef::new("U2", "VDD"),
            ],
        })?;
        doc.add_net(SchematicNet {
            name: "GND".to_string(),
            pins: vec![
                PinRef::new("J1", "GND"),
                PinRef::new("U1", "GND"),
                PinRef::new("C1", "2"),
                PinRef::new("U2", "GND"),
                PinRef::new("D1", "K"),
            ],
        })?;
        doc.add_net(SchematicNet {
            name: "I2C_SDA".to_string(),
            pins: vec![PinRef::new("J1", "SDA"), PinRef::new("U2", "SDA")],
        })?;
        doc.add_net(SchematicNet {
            name: "I2C_SCL".to_string(),
            pins: vec![PinRef::new("J1", "SCL"), PinRef::new("U2", "SCL")],
        })?;
        doc.add_net(SchematicNet {
            name: "LED_DRV".to_string(),
            pins: vec![PinRef::new("U2", "STAT"), PinRef::new("R1", "1")],
        })?;
        doc.add_net(SchematicNet {
            name: "LED_ANODE".to_string(),
            pins: vec![PinRef::new("R1", "2"), PinRef::new("D1", "A")],
        })?;

        doc.compile_netlist()?;

        // J1: 4-pin 2.54 mm through-hole header along left side
        doc.add_placement(FootprintPlacement {
            refdes: "J1".to_string(),
            x_mm: 10.0,
            y_mm: 20.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                th_pad("VIN", 0.0, 4.5, 1.5, 0.8),
                th_pad("GND", 0.0, 1.5, 1.5, 0.8),
                th_pad("SDA", 0.0, -1.5, 1.5, 0.8),
                th_pad("SCL", 0.0, -4.5, 1.5, 0.8),
            ],
        })?;

        // U1: SOT-223 LDO regulator (top SMD)
        doc.add_placement(FootprintPlacement {
            refdes: "U1".to_string(),
            x_mm: 21.0,
            y_mm: 26.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                smd_pad("VIN", -2.5, 0.0, 1.2, 1.8, PadLayers::TopOnly),
                smd_pad("GND", 0.0, 0.0, 1.2, 1.8, PadLayers::TopOnly),
                smd_pad("VOUT", 2.5, 0.0, 1.2, 1.8, PadLayers::TopOnly),
            ],
        })?;

        // C1: 0805 decoupling cap on BOTTOM copper (exercises GBL/GBS/GBO/GBP!)
        doc.add_placement(FootprintPlacement {
            refdes: "C1".to_string(),
            x_mm: 30.0,
            y_mm: 29.0,
            rotation_deg: 0.0,
            side: Layer::BottomCopper,
            pads: vec![
                smd_pad("1", -1.5, 0.0, 1.2, 1.3, PadLayers::BottomOnly),
                smd_pad("2", 1.5, 0.0, 1.2, 1.3, PadLayers::BottomOnly),
            ],
        })?;

        // U2: Sensor/MCU IC (top SMD, wide pitch for generous mask bridges)
        doc.add_placement(FootprintPlacement {
            refdes: "U2".to_string(),
            x_mm: 34.0,
            y_mm: 18.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                smd_pad("VDD", -3.0, 2.5, 1.0, 1.5, PadLayers::TopOnly),
                smd_pad("GND", 0.0, 2.5, 1.0, 1.5, PadLayers::TopOnly),
                smd_pad("STAT", 3.0, 2.5, 1.0, 1.5, PadLayers::TopOnly),
                smd_pad("SDA", -3.0, -2.5, 1.0, 1.5, PadLayers::TopOnly),
                smd_pad("SCL", 0.0, -2.5, 1.0, 1.5, PadLayers::TopOnly),
            ],
        })?;

        // R1: 0805 LED resistor (top SMD)
        doc.add_placement(FootprintPlacement {
            refdes: "R1".to_string(),
            x_mm: 46.0,
            y_mm: 24.0,
            rotation_deg: 0.0,
            side: Layer::TopCopper,
            pads: vec![
                smd_pad("1", -1.5, 0.0, 1.2, 1.3, PadLayers::TopOnly),
                smd_pad("2", 1.5, 0.0, 1.2, 1.3, PadLayers::TopOnly),
            ],
        })?;

        // D1: 0805 status LED (top SMD)
        doc.add_placement(FootprintPlacement {
            refdes: "D1".to_string(),
            x_mm: 48.0,
            y_mm: 15.0,
            rotation_deg: 90.0,
            side: Layer::TopCopper,
            pads: vec![
                smd_pad("A", 1.5, 0.0, 1.2, 1.3, PadLayers::TopOnly),
                smd_pad("K", -1.5, 0.0, 1.2, 1.3, PadLayers::TopOnly),
            ],
        })?;

        // 4 corner M3 NPTH mounting holes (3.2 mm drill, well clear of edges & copper)
        for (x_mm, y_mm) in [(4.0, 4.0), (56.0, 4.0), (4.0, 36.0), (56.0, 36.0)] {
            doc.add_mounting_hole(MountingHole {
                x_mm,
                y_mm,
                drill_mm: 3.2,
            })?;
        }

        Ok(doc)
    }
}

/// Re-reads every file in an exported fab bundle directory, verifies SHA-256 against
/// `manifest.txt`, rejects missing/unexpected/tampered files, validates `board.bspcb2`
/// (ERC=0, DRC=0), checks Gerber X2 `%TF.FileFunction*%` headers & Excellon drill parse,
/// and runs full `eda_pcb::verify_fab_package` round-trip verification against disk files.
pub fn verify_fab_bundle(dir: &Path) -> Result<FabBundleVerification, String> {
    let manifest_path = dir.join(FAB_BUNDLE_MANIFEST_FILE);
    let manifest_text = read_regular_file(&manifest_path, MAX_BUNDLE_FILE_BYTES)?;
    let manifest_sha256 = sha256_hex(manifest_text.as_bytes());

    let mut lines = manifest_text.lines();
    let header = lines
        .next()
        .ok_or_else(|| format!("Empty manifest in {}", dir.display()))?;
    if header != FAB_MANIFEST_HEADER {
        return Err(format!(
            "Unsupported fab bundle manifest header `{header}` (expected `{FAB_MANIFEST_HEADER}`)"
        ));
    }

    let mut manifest_hashes: BTreeMap<String, String> = BTreeMap::new();
    for (idx, line) in lines.enumerate() {
        let Some((digest, name)) = line.split_once("  ") else {
            return Err(format!(
                "Malformed manifest entry at line {}: `{line}`",
                idx + 2
            ));
        };
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "Invalid SHA-256 digest in manifest for `{name}`: `{digest}`"
            ));
        }
        if name.is_empty() || name.contains('/') || name.contains('\\') || name == ".." {
            return Err(format!("Unsafe filename in manifest: `{name}`"));
        }
        if manifest_hashes
            .insert(name.to_string(), digest.to_string())
            .is_some()
        {
            return Err(format!("Duplicate manifest entry `{name}`"));
        }
    }

    let required_files = [
        FAB_BUNDLE_BOARD_FILE,
        FAB_BUNDLE_GTL,
        FAB_BUNDLE_GBL,
        FAB_BUNDLE_GTS,
        FAB_BUNDLE_GBS,
        FAB_BUNDLE_GTO,
        FAB_BUNDLE_GBO,
        FAB_BUNDLE_GTP,
        FAB_BUNDLE_GBP,
        FAB_BUNDLE_GKO,
        FAB_BUNDLE_PTH_DRL,
        FAB_BUNDLE_NPTH_DRL,
        FAB_BUNDLE_BOM_CSV,
        FAB_BUNDLE_CENTROID_CSV,
    ];
    let required_set: BTreeSet<&str> = required_files.iter().copied().collect();

    for req in &required_files {
        if !manifest_hashes.contains_key(*req) {
            return Err(format!("Manifest missing required bundle file `{req}`"));
        }
    }
    for name in manifest_hashes.keys() {
        if !required_set.contains(name.as_str()) {
            return Err(format!("Manifest lists unexpected file `{name}`"));
        }
    }

    // Check directory listing for unexpected/stray files or subdirectories.
    let mut seen_dir_files = BTreeSet::new();
    for entry in fs::read_dir(dir).map_err(err_str)? {
        let entry = entry.map_err(err_str)?;
        let fname = entry.file_name();
        let Some(name) = fname.to_str() else {
            return Err("Non-UTF-8 filename in fab bundle directory".into());
        };
        if name != FAB_BUNDLE_MANIFEST_FILE && !required_set.contains(name) {
            return Err(format!("Unexpected file in fab bundle: `{name}`"));
        }
        let meta = fs::symlink_metadata(entry.path()).map_err(err_str)?;
        if !meta.is_file() {
            return Err(format!("Expected regular file in fab bundle: `{name}`"));
        }
        seen_dir_files.insert(name.to_string());
    }

    // Re-read every manifest file and verify SHA-256.
    let mut disk_contents: BTreeMap<String, String> = BTreeMap::new();
    for (name, expected_digest) in &manifest_hashes {
        if !seen_dir_files.contains(name) {
            return Err(format!("Missing bundle file `{name}`"));
        }
        let text = read_regular_file(&dir.join(name), MAX_BUNDLE_FILE_BYTES)?;
        let actual_digest = sha256_hex(text.as_bytes());
        if actual_digest != *expected_digest {
            return Err(format!(
                "SHA-256 mismatch for bundle file `{name}` (expected {expected_digest}, got {actual_digest})"
            ));
        }
        disk_contents.insert(name.clone(), text);
    }

    let mut doc = EdaBoardDocument::decode_bspcb2(
        disk_contents
            .get(FAB_BUNDLE_BOARD_FILE)
            .ok_or("missing board.bspcb2")?,
    )?;
    let drc = doc.validate_for_fab()?;

    // Verify Gerber X2 %TF.FileFunction*% headers on all 9 Gerber layers.
    let expected_functions = [
        (FAB_BUNDLE_GTL, "Copper,L1,Top"),
        (FAB_BUNDLE_GBL, "Copper,L2,Bot"),
        (FAB_BUNDLE_GTS, "Soldermask,Top"),
        (FAB_BUNDLE_GBS, "Soldermask,Bot"),
        (FAB_BUNDLE_GTO, "Legend,Top"),
        (FAB_BUNDLE_GBO, "Legend,Bot"),
        (FAB_BUNDLE_GTP, "Paste,Top"),
        (FAB_BUNDLE_GBP, "Paste,Bot"),
        (FAB_BUNDLE_GKO, "Profile,NP"),
    ];
    for (file_name, expected_fn) in expected_functions {
        let gbr = disk_contents
            .get(file_name)
            .ok_or_else(|| format!("missing Gerber file `{file_name}`"))?;
        let parsed = parse_gerber_rs274x(gbr)
            .map_err(|e| format!("Gerber X2 parse error in `{file_name}`: {e}"))?;
        let actual_fn = parsed.file_function().unwrap_or("");
        if actual_fn != expected_fn {
            return Err(format!(
                "Gerber X2 FileFunction mismatch in `{file_name}`: expected `{expected_fn}`, got `{actual_fn}`"
            ));
        }
    }

    // Verify both Excellon drill files parse cleanly.
    for drl_name in [FAB_BUNDLE_PTH_DRL, FAB_BUNDLE_NPTH_DRL] {
        let drl = disk_contents
            .get(drl_name)
            .ok_or_else(|| format!("missing drill file `{drl_name}`"))?;
        let parsed = parse_excellon(drl)
            .map_err(|e| format!("Excellon parse error in `{drl_name}`: {e}"))?;
        if !parsed.unit_mm {
            return Err(format!("Excellon file `{drl_name}` is not in millimeters"));
        }
    }

    let disk_package = FabPackage {
        top_copper_gtl: disk_contents.remove(FAB_BUNDLE_GTL).unwrap(),
        bottom_copper_gbl: disk_contents.remove(FAB_BUNDLE_GBL).unwrap(),
        top_solder_mask_gts: disk_contents.remove(FAB_BUNDLE_GTS).unwrap(),
        bottom_solder_mask_gbs: disk_contents.remove(FAB_BUNDLE_GBS).unwrap(),
        top_silkscreen_gto: disk_contents.remove(FAB_BUNDLE_GTO).unwrap(),
        bottom_silkscreen_gbo: disk_contents.remove(FAB_BUNDLE_GBO).unwrap(),
        top_solder_paste_gtp: disk_contents.remove(FAB_BUNDLE_GTP).unwrap(),
        bottom_solder_paste_gbp: disk_contents.remove(FAB_BUNDLE_GBP).unwrap(),
        board_outline_gko: disk_contents.remove(FAB_BUNDLE_GKO).unwrap(),
        pth_drill_excellon: disk_contents.remove(FAB_BUNDLE_PTH_DRL).unwrap(),
        npth_drill_excellon: disk_contents.remove(FAB_BUNDLE_NPTH_DRL).unwrap(),
        bom_csv: disk_contents.remove(FAB_BUNDLE_BOM_CSV).unwrap(),
        centroid_csv: disk_contents.remove(FAB_BUNDLE_CENTROID_CSV).unwrap(),
    };

    let fab_report = verify_fab_package(
        &doc.board,
        &disk_package,
        &doc.fab_options,
        FAB_VERIFY_TOL_MM,
    )
    .map_err(err_str)?;

    if fab_report.silk_over_pad_violations != 0 {
        return Err(format!(
            "Fab verification reported {} silk-over-pad violation(s)",
            fab_report.silk_over_pad_violations
        ));
    }
    if fab_report.mask_bridge_violations != 0 {
        return Err(format!(
            "Fab verification reported {} solder mask bridge violation(s)",
            fab_report.mask_bridge_violations
        ));
    }

    Ok(FabBundleVerification {
        board_name: doc.name,
        verified_files: manifest_hashes.len(),
        manifest_sha256,
        drc_violations: drc.violations.len(),
        fab_report,
    })
}

fn build_structural_netlist(schematic: &Schematic) -> Result<Netlist, String> {
    let mut nets = Vec::with_capacity(schematic.nets.len());
    let mut pin_to_net = BTreeMap::new();
    let mut seen_names = BTreeSet::new();

    for (idx, net) in schematic.nets.iter().enumerate() {
        if net.name.trim().is_empty() {
            return Err("net has empty name".into());
        }
        if !seen_names.insert(net.name.as_str()) {
            return Err(format!("duplicate net `{}`", net.name));
        }
        let id = u32::try_from(idx)
            .map(NetId)
            .map_err(|_| "net count exceeds u32 NetId capacity".to_string())?;
        // PcbBoard::validate_net_ownership requires >= 2 pins per netlist entry;
        // preserve NetId(idx) for all valid >= 2-pin nets while skipping incomplete
        // single-pin draft nets.
        if net.pins.len() < 2 {
            continue;
        }
        let mut seen_in_net = BTreeSet::new();
        for pr in &net.pins {
            if !seen_in_net.insert(pr) {
                return Err(format!(
                    "net `{}` lists pin `{}.{}` more than once",
                    net.name, pr.refdes, pr.pin
                ));
            }
            if pin_to_net.insert(pr.clone(), id).is_some() {
                return Err(format!(
                    "pin `{}.{}` belongs to multiple nets",
                    pr.refdes, pr.pin
                ));
            }
        }
        nets.push(NetlistEntry {
            id,
            name: net.name.clone(),
            pins: net.pins.clone(),
        });
    }

    Ok(Netlist { nets, pin_to_net })
}

fn th_pad(pin: &str, rel_x_mm: f64, rel_y_mm: f64, diam_mm: f64, drill_mm: f64) -> PadDef {
    PadDef {
        pin: pin.to_string(),
        rel_x_mm,
        rel_y_mm,
        shape: PadShape::Circle {
            diameter_mm: diam_mm,
        },
        drill_mm: Some(drill_mm),
        layers: PadLayers::ThroughHole,
    }
}

fn smd_pad(
    pin: &str,
    rel_x_mm: f64,
    rel_y_mm: f64,
    width_mm: f64,
    height_mm: f64,
    layers: PadLayers,
) -> PadDef {
    PadDef {
        pin: pin.to_string(),
        rel_x_mm,
        rel_y_mm,
        shape: PadShape::Rect {
            width_mm,
            height_mm,
        },
        drill_mm: None,
        layers,
    }
}

fn err_str(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn write_new_file(path: &Path, content: &str) -> Result<(), String> {
    let mut f = fs::File::create_new(path).map_err(|e| format!("Choose a new file: {e}"))?;
    f.write_all(content.as_bytes())
        .and_then(|_| f.sync_all())
        .map_err(err_str)
}

fn read_regular_file(path: &Path, max_bytes: u64) -> Result<String, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("Expected regular file: {}", path.display()));
    }
    if meta.len() > max_bytes {
        return Err(format!(
            "File {} exceeds max size ({} > {max_bytes} bytes)",
            path.display(),
            meta.len()
        ));
    }
    let mut text = String::new();
    fs::File::open(path)
        .map_err(err_str)?
        .take(max_bytes + 1)
        .read_to_string(&mut text)
        .map_err(err_str)?;
    Ok(text)
}

fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

pub(crate) fn canonical_quarter_turns(rotation_deg: f64) -> Result<u8, String> {
    if !rotation_deg.is_finite() {
        return Err("placement rotation_deg must be finite".into());
    }
    const TOL: f64 = 1e-9;
    if (rotation_deg - 0.0).abs() <= TOL {
        Ok(0)
    } else if (rotation_deg - 90.0).abs() <= TOL {
        Ok(1)
    } else if (rotation_deg - 180.0).abs() <= TOL {
        Ok(2)
    } else if (rotation_deg - 270.0).abs() <= TOL {
        Ok(3)
    } else {
        Err(format!(
            "rotation_deg must be one of {{0, 90, 180, 270}}, got {rotation_deg}"
        ))
    }
}

pub(crate) fn canonical_delta_quarter_turns(delta_deg: f64) -> Result<i64, String> {
    if !delta_deg.is_finite() {
        return Err("rotation delta_deg must be finite".into());
    }
    let scaled = delta_deg / 90.0;
    let rounded = scaled.round();
    if rounded.abs() > 1e9 || (delta_deg - rounded * 90.0).abs() > 1e-9 {
        return Err(format!(
            "rotation delta_deg must be a multiple of 90 degrees, got {delta_deg}"
        ));
    }
    Ok(rounded as i64)
}

pub(crate) fn quarter_turns_to_deg(quarter_turns: u8) -> f64 {
    match quarter_turns % 4 {
        0 => 0.0,
        1 => 90.0,
        2 => 180.0,
        _ => 270.0,
    }
}

fn rotate_pad_offset(rx: f64, ry: f64, quarter_turns: u8) -> (f64, f64) {
    match quarter_turns % 4 {
        0 => (rx, ry),
        1 => (-ry, rx),
        2 => (-rx, -ry),
        _ => (ry, -rx),
    }
}

fn pad_half_extents(shape: PadShape, quarter_turns: u8) -> Result<(f64, f64), String> {
    match shape {
        PadShape::Circle { diameter_mm } => {
            if !diameter_mm.is_finite() || diameter_mm <= 0.0 {
                return Err(format!("diameter_mm must be > 0, got {diameter_mm}"));
            }
            let r = diameter_mm * 0.5;
            Ok((r, r))
        }
        PadShape::Rect {
            width_mm,
            height_mm,
        }
        | PadShape::Oblong {
            width_mm,
            height_mm,
        } => {
            if !width_mm.is_finite() || width_mm <= 0.0 {
                return Err(format!("width_mm must be > 0, got {width_mm}"));
            }
            if !height_mm.is_finite() || height_mm <= 0.0 {
                return Err(format!("height_mm must be > 0, got {height_mm}"));
            }
            if quarter_turns % 2 == 1 {
                Ok((height_mm * 0.5, width_mm * 0.5))
            } else {
                Ok((width_mm * 0.5, height_mm * 0.5))
            }
        }
    }
}

fn fmt_f64(v: f64) -> Result<String, String> {
    if !v.is_finite() {
        return Err("non-finite floating point value in .bspcb2".into());
    }
    let normalized = if v == 0.0 { 0.0 } else { v };
    Ok(normalized.to_string())
}

fn parse_f64(s: &str, line_no: usize) -> Result<f64, String> {
    let v: f64 = s
        .parse()
        .map_err(|_| format!("line {line_no}: invalid float `{s}`"))?;
    if !v.is_finite() {
        return Err(format!("line {line_no}: non-finite float `{s}`"));
    }
    Ok(if v == 0.0 { 0.0 } else { v })
}

fn parse_bool01(s: &str, line_no: usize) -> Result<bool, String> {
    match s {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(format!("line {line_no}: expected 0 or 1, got `{s}`")),
    }
}

fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out
}

fn unescape_field(s: &str) -> Result<String, String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => {
                    return Err(format!("invalid escape sequence `\\{other}` in .bspcb2"));
                }
                None => return Err("dangling escape at end of .bspcb2 field".into()),
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn pin_dir_str(dir: PinDirection) -> &'static str {
    match dir {
        PinDirection::Input => "IN",
        PinDirection::Output => "OUT",
        PinDirection::Bidirectional => "BIDIR",
        PinDirection::PowerIn => "PWR_IN",
        PinDirection::PowerOut => "PWR_OUT",
        PinDirection::Passive => "PASSIVE",
    }
}

fn parse_pin_dir(s: &str, line_no: usize) -> Result<PinDirection, String> {
    match s {
        "IN" => Ok(PinDirection::Input),
        "OUT" => Ok(PinDirection::Output),
        "BIDIR" => Ok(PinDirection::Bidirectional),
        "PWR_IN" => Ok(PinDirection::PowerIn),
        "PWR_OUT" => Ok(PinDirection::PowerOut),
        "PASSIVE" => Ok(PinDirection::Passive),
        _ => Err(format!("line {line_no}: unknown pin direction `{s}`")),
    }
}

fn layer_str(layer: Layer) -> &'static str {
    match layer {
        Layer::TopCopper => "TOP",
        Layer::BottomCopper => "BOT",
    }
}

fn parse_layer(s: &str, line_no: usize) -> Result<Layer, String> {
    match s {
        "TOP" => Ok(Layer::TopCopper),
        "BOT" => Ok(Layer::BottomCopper),
        _ => Err(format!("line {line_no}: unknown layer `{s}`")),
    }
}

fn pad_layers_str(layers: PadLayers) -> &'static str {
    match layers {
        PadLayers::TopOnly => "TOP",
        PadLayers::BottomOnly => "BOT",
        PadLayers::ThroughHole => "TH",
    }
}

fn parse_pad_layers(s: &str, line_no: usize) -> Result<PadLayers, String> {
    match s {
        "TOP" => Ok(PadLayers::TopOnly),
        "BOT" => Ok(PadLayers::BottomOnly),
        "TH" => Ok(PadLayers::ThroughHole),
        _ => Err(format!("line {line_no}: unknown pad layers `{s}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eda_board_doc_escapes_special_fields_and_round_trips() {
        let mut doc = EdaBoardDocument::new("rev\\1\talpha", 30.0, 20.0).unwrap();
        doc.add_component(SchematicComponent {
            refdes: "U1".into(),
            footprint: "SOT-23".into(),
            value: "10k\t1%\\SMD".into(),
            pins: vec![
                SchematicPin {
                    name: "1".into(),
                    direction: PinDirection::PowerOut,
                },
                SchematicPin {
                    name: "2".into(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .unwrap();
        doc.add_component(SchematicComponent {
            refdes: "R1".into(),
            footprint: "0805".into(),
            value: "1k 5%".into(),
            pins: vec![
                SchematicPin {
                    name: "1".into(),
                    direction: PinDirection::PowerIn,
                },
                SchematicPin {
                    name: "2".into(),
                    direction: PinDirection::Passive,
                },
            ],
        })
        .unwrap();
        doc.add_net(SchematicNet {
            name: "VCC".into(),
            pins: vec![PinRef::new("U1", "1"), PinRef::new("R1", "1")],
        })
        .unwrap();
        doc.add_net(SchematicNet {
            name: "GND".into(),
            pins: vec![PinRef::new("U1", "2"), PinRef::new("R1", "2")],
        })
        .unwrap();
        doc.compile_netlist().unwrap();
        let encoded = doc.encode_bspcb2().unwrap();
        let decoded = EdaBoardDocument::decode_bspcb2(&encoded).unwrap();
        assert_eq!(decoded.name, doc.name);
        assert_eq!(decoded.schematic, doc.schematic);
        assert_eq!(decoded.board, doc.board);
    }

    #[test]
    fn eda_board_doc_rejects_erc_violation_and_empty_name() {
        assert!(EdaBoardDocument::new("   ", 20.0, 20.0).is_err());
        let mut doc = EdaBoardDocument::new("bad_erc", 20.0, 20.0).unwrap();
        doc.add_component(SchematicComponent {
            refdes: "U1".into(),
            footprint: "IC".into(),
            value: "UNPOWERED".into(),
            pins: vec![SchematicPin {
                name: "VDD".into(),
                direction: PinDirection::PowerIn,
            }],
        })
        .unwrap();
        doc.add_component(SchematicComponent {
            refdes: "R1".into(),
            footprint: "0805".into(),
            value: "10k".into(),
            pins: vec![SchematicPin {
                name: "1".into(),
                direction: PinDirection::Passive,
            }],
        })
        .unwrap();
        doc.add_net(SchematicNet {
            name: "UNPOWERED_VDD".into(),
            pins: vec![PinRef::new("U1", "VDD"), PinRef::new("R1", "1")],
        })
        .unwrap();
        assert!(doc.run_erc().is_err());
        assert_eq!(doc.last_erc_passed, Some(false));
        assert!(doc.summary_line().contains("erc=err"));
    }
}
