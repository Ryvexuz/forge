//! Unified Simulation & Analysis Suite panel (Node 4.8 / GAP-12).
//!
//! Orchestrates all five simulation benchmarks (`fem`, `cfd`, `multiphysics`,
//! `block-sim`, `matrix-lang`) via `sim-studio`, renders real non-blank offscreen
//! RGBA frames directly from `cfd::MacCavity` and `multiphysics::ThermalBox`
//! solver fields, enforces fail-closed fault injection, and publishes suite
//! reports and field frame artifacts into `AssetDb`.

use std::collections::{BTreeMap, HashSet};

use asset_db::AssetKind;
use live_link::LiveDocument;
use sim_studio::{
    CfdFieldSnapshot, FaultTarget, MultiphysicsThermalSnapshot, SimStudioApp, SuiteRunOutput,
};

use crate::modes_ui::{UiRect, draw_button};
use crate::viewport::{StudioFramebuffer, rgb};

/// AssetDb URI for the structured 5-benchmark Simulation Suite report published by `RUN SUITE`.
pub const SIM_SUITE_REPORT_URI: &str = "sim://benchmarks/suite_report";
/// AssetDb URI for the detailed JSON Simulation Suite report.
pub const SIM_SUITE_JSON_URI: &str = "sim://benchmarks/suite_report.json";
/// AssetDb URI for the rendered 2D CFD cavity field PNG.
pub const SIM_CFD_FRAME_URI: &str = "sim://fields/cfd_cavity.png";
/// AssetDb URI for the rendered 3D Multiphysics thermal-elastic slice PNG.
pub const SIM_THERMAL_FRAME_URI: &str = "sim://fields/multiphysics_thermal.png";

/// Entry button placed on a free row at the bottom of the SimAnalysis left inspector
/// (below the FEM preview card `y = 426..631`, above the inspector bottom `y = 666`),
/// leaving the existing 44-character status line and all FEM/Motor/Notebook controls untouched.
pub const TOGGLE_BTN: UiRect = UiRect::new(32, 637, 278, 22);

/// Header buttons shown while the Simulation Suite overlay is active.
pub const RUN_SUITE_BTN: UiRect = UiRect::new(430, 76, 118, 32);
pub const OVERVIEW_BTN: UiRect = UiRect::new(556, 76, 108, 32);
pub const CFD_VIEW_BTN: UiRect = UiRect::new(672, 76, 118, 32);
pub const THERMAL_VIEW_BTN: UiRect = UiRect::new(798, 76, 128, 32);
pub const CHANNEL_BTN: UiRect = UiRect::new(934, 76, 124, 32);
pub const BACK_FEM_BTN: UiRect = UiRect::new(1150, 76, 98, 32);

const DEFAULT_CFD_FRAME_W: u32 = 320;
const DEFAULT_CFD_FRAME_H: u32 = 320;
const DEFAULT_THERMAL_FRAME_W: u32 = 320;
const DEFAULT_THERMAL_FRAME_H: u32 = 192;

const INK: u32 = rgb(228, 238, 250);
const MUTED: u32 = rgb(154, 176, 202);
const AMBER: u32 = rgb(242, 184, 58);
const MINT: u32 = rgb(104, 222, 176);
const CORAL: u32 = rgb(252, 128, 104);
const PANEL_BG: u32 = rgb(22, 28, 40);
const PANEL_BORDER: u32 = rgb(52, 66, 88);

/// Active view inside the Simulation Suite overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimSuiteView {
    /// Hidden: standard FEM / Motor / Notebook SimAnalysis UI is displayed.
    Hidden,
    /// Unified 5-benchmark dashboard with side-by-side CFD and Multiphysics previews.
    Overview,
    /// Full 2D MAC Navier-Stokes CFD velocity/pressure field view.
    CfdField,
    /// Full 3D coupled thermo-elastic Multiphysics thermal/stress field view.
    MultiphysicsThermal,
}

/// Scalar channel visualized in the `CfdField` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CfdChannel {
    Speed,
    Pressure,
}

impl CfdChannel {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Speed => "VELOCITY |U|",
            Self::Pressure => "PRESSURE P",
        }
    }

    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Speed => Self::Pressure,
            Self::Pressure => Self::Speed,
        }
    }
}

/// Scalar channel visualized in the `MultiphysicsThermal` view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThermalChannel {
    TemperatureK,
    VonMisesPa,
}

impl ThermalChannel {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::TemperatureK => "TEMP (K)",
            Self::VonMisesPa => "VON MISES (MPa)",
        }
    }

    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::TemperatureK => Self::VonMisesPa,
            Self::VonMisesPa => Self::TemperatureK,
        }
    }
}

/// Interactive actions supported by `SimSuitePanel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimSuiteAction {
    /// Toggle between the standard SimAnalysis FEM panel and the Sim Suite overlay.
    Toggle,
    /// Run all 5 sim benchmarks, render CFD + Multiphysics offscreen frames, and publish to AssetDb.
    RunSuite,
    /// Select a specific view (`Hidden`, `Overview`, `CfdField`, `MultiphysicsThermal`).
    SelectView(SimSuiteView),
    /// Cycle the CFD scalar channel (`Speed` <-> `Pressure`).
    CycleCfdChannel,
    /// Cycle the Multiphysics thermal channel (`TemperatureK` <-> `VonMisesPa`).
    CycleThermalChannel,
    /// Cycle whichever scalar channel belongs to the currently active field view.
    CycleActiveChannel,
    /// Run the suite with an injected fault on the given solver (always fails closed).
    InjectFault(FaultTarget),
}

/// Offscreen RGBA8 frame rendered directly from a live solver field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenFieldFrame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 pixel buffer (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

impl OffscreenFieldFrame {
    /// Counts distinct 24-bit RGB colors present in the rendered frame.
    #[must_use]
    pub fn distinct_color_count(&self) -> usize {
        let mut seen = HashSet::new();
        for px in self.rgba.as_chunks::<4>().0 {
            let key = ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32);
            seen.insert(key);
        }
        seen.len()
    }

    /// Returns `max_luma - min_luma` across the frame (`0..=255`).
    #[must_use]
    pub fn luminance_span(&self) -> u8 {
        if self.rgba.len() < 4 {
            return 0;
        }
        let mut min_l = 255u8;
        let mut max_l = 0u8;
        for px in self.rgba.as_chunks::<4>().0 {
            let luma = ((u32::from(px[0]) * 77 + u32::from(px[1]) * 150 + u32::from(px[2]) * 29)
                >> 8) as u8;
            min_l = min_l.min(luma);
            max_l = max_l.max(luma);
        }
        max_l.saturating_sub(min_l)
    }

    /// Returns `true` iff dimensions are valid, buffer size matches, and the frame
    /// contains non-trivial color and luminance variation (not blank or flat).
    #[must_use]
    pub fn is_non_blank(&self) -> bool {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(4));
        if expected != Some(self.rgba.len()) || self.width == 0 || self.height == 0 {
            return false;
        }
        self.distinct_color_count() >= 16 && self.luminance_span() >= 24
    }

    /// Encodes this RGBA8 offscreen frame as a real PNG byte stream.
    pub fn to_png_bytes(&self) -> Result<Vec<u8>, String> {
        mediaio::export_rgba_png_bytes(self.width, self.height, &self.rgba)
            .map_err(|e| format!("encode sim field PNG: {e}"))
    }
}

/// Receipt returned after a successful `RUN SUITE` execution and `AssetDb` publication.
#[derive(Debug, Clone, PartialEq)]
pub struct SimSuiteRunReceipt {
    pub report_uri: String,
    pub json_uri: String,
    pub cfd_frame_uri: String,
    pub thermal_frame_uri: String,
    pub report_version: u64,
    pub passed_count: usize,
    pub total_benchmarks: usize,
    pub total_ms: f64,
}

/// Stateful Simulation Suite panel owned by `StudioInteractiveState`.
#[derive(Debug, Clone)]
pub struct SimSuitePanel {
    view: SimSuiteView,
    cfd_channel: CfdChannel,
    thermal_channel: ThermalChannel,
    last_output: Option<SuiteRunOutput>,
    cfd_frame: Option<OffscreenFieldFrame>,
    thermal_frame: Option<OffscreenFieldFrame>,
    last_error: Option<String>,
    run_count: u64,
}

impl Default for SimSuitePanel {
    fn default() -> Self {
        Self {
            view: SimSuiteView::Hidden,
            cfd_channel: CfdChannel::Speed,
            thermal_channel: ThermalChannel::TemperatureK,
            last_output: None,
            cfd_frame: None,
            thermal_frame: None,
            last_error: None,
            run_count: 0,
        }
    }
}

impl SimSuitePanel {
    #[must_use]
    pub fn visible(&self) -> bool {
        self.view != SimSuiteView::Hidden
    }

    #[must_use]
    pub fn view(&self) -> SimSuiteView {
        self.view
    }

    pub fn set_view(&mut self, view: SimSuiteView) {
        self.view = view;
    }

    #[must_use]
    pub fn cfd_channel(&self) -> CfdChannel {
        self.cfd_channel
    }

    #[must_use]
    pub fn thermal_channel(&self) -> ThermalChannel {
        self.thermal_channel
    }

    #[must_use]
    pub fn last_output(&self) -> Option<&SuiteRunOutput> {
        self.last_output.as_ref()
    }

    #[must_use]
    pub fn cfd_frame(&self) -> Option<&OffscreenFieldFrame> {
        self.cfd_frame.as_ref()
    }

    #[must_use]
    pub fn thermal_frame(&self) -> Option<&OffscreenFieldFrame> {
        self.thermal_frame.as_ref()
    }

    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    #[must_use]
    pub fn run_count(&self) -> u64 {
        self.run_count
    }

    /// Re-renders offscreen field frames from the cached solver snapshots when the
    /// visualization channel changes.
    pub fn refresh_field_frames(&mut self) {
        if let Some(out) = &self.last_output {
            self.cfd_frame = Some(render_cfd_field_rgba(
                &out.cfd_field,
                self.cfd_channel,
                DEFAULT_CFD_FRAME_W,
                DEFAULT_CFD_FRAME_H,
            ));
            self.thermal_frame = Some(render_multiphysics_thermal_rgba(
                &out.thermal_field,
                self.thermal_channel,
                DEFAULT_THERMAL_FRAME_W,
                DEFAULT_THERMAL_FRAME_H,
            ));
        }
    }

    /// Executes all five simulation benchmarks (`fem`, `cfd`, `multiphysics`, `block-sim`,
    /// `matrix-lang`), renders non-blank CFD and Multiphysics offscreen RGBA frames, and
    /// publishes report + PNG field records into `doc.db` (`AssetDb`).
    ///
    /// Fails closed on any solver failure, tolerance breach, or injected fault without
    /// publishing passing artifacts or overwriting previously valid results.
    pub fn run_suite(
        &mut self,
        doc: &mut LiveDocument,
        inject_fault: Option<FaultTarget>,
    ) -> Result<SimSuiteRunReceipt, String> {
        let output = match SimStudioApp::run_suite_with_fields(inject_fault) {
            Ok(out) => out,
            Err(err) => {
                let msg = format!("Sim suite failed closed: {err}");
                self.last_error = Some(msg.clone());
                return Err(msg);
            }
        };

        if !output.report.all_passed() || output.report.benchmarks.len() != FaultTarget::ALL.len() {
            let msg = format!(
                "Sim suite incomplete: {}/{} passed",
                output.report.passed_count(),
                FaultTarget::ALL.len()
            );
            self.last_error = Some(msg.clone());
            return Err(msg);
        }

        let cfd_frame = render_cfd_field_rgba(
            &output.cfd_field,
            self.cfd_channel,
            DEFAULT_CFD_FRAME_W,
            DEFAULT_CFD_FRAME_H,
        );
        let thermal_frame = render_multiphysics_thermal_rgba(
            &output.thermal_field,
            self.thermal_channel,
            DEFAULT_THERMAL_FRAME_W,
            DEFAULT_THERMAL_FRAME_H,
        );
        if !cfd_frame.is_non_blank() {
            let msg = "CFD offscreen field frame rendered blank".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        if !thermal_frame.is_non_blank() {
            let msg = "Multiphysics thermal offscreen frame rendered blank".to_string();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }

        let cfd_png = cfd_frame.to_png_bytes()?;
        let thermal_png = thermal_frame.to_png_bytes()?;

        let kv_report = output.report.to_kv_report();
        let json_report = build_suite_json_with_fields(&output);

        let mut report_meta = BTreeMap::new();
        report_meta.insert("studio".into(), "Sim and Analysis Studio".into());
        report_meta.insert("node".into(), "4.8".into());
        report_meta.insert("passed".into(), output.report.passed_count().to_string());
        report_meta.insert("total".into(), FaultTarget::ALL.len().to_string());
        for target in FaultTarget::ALL {
            report_meta.insert(target.as_str().into(), "ok".into());
        }

        let report_id = doc.db.upsert(
            SIM_SUITE_REPORT_URI,
            AssetKind::Generic,
            kv_report.into_bytes(),
            report_meta.clone(),
        );
        let json_id = doc.db.upsert(
            SIM_SUITE_JSON_URI,
            AssetKind::Generic,
            json_report.into_bytes(),
            report_meta,
        );

        let mut cfd_meta = BTreeMap::new();
        cfd_meta.insert("studio".into(), "Sim and Analysis Studio".into());
        cfd_meta.insert("node".into(), "3.20".into());
        cfd_meta.insert("solver".into(), "cfd".into());
        cfd_meta.insert("channel".into(), self.cfd_channel.label().into());
        cfd_meta.insert("width".into(), cfd_frame.width.to_string());
        cfd_meta.insert("height".into(), cfd_frame.height.to_string());
        cfd_meta.insert("re".into(), format!("{:.1}", output.cfd_field.re));
        cfd_meta.insert(
            "max_div".into(),
            format!("{:.3e}", output.cfd_field.max_div),
        );
        cfd_meta.insert(
            "max_speed".into(),
            format!("{:.4}", output.cfd_field.max_speed),
        );
        let cfd_id = doc
            .db
            .upsert(SIM_CFD_FRAME_URI, AssetKind::Texture, cfd_png, cfd_meta);

        let mut thermal_meta = BTreeMap::new();
        thermal_meta.insert("studio".into(), "Sim and Analysis Studio".into());
        thermal_meta.insert("node".into(), "3.21".into());
        thermal_meta.insert("solver".into(), "multiphysics".into());
        thermal_meta.insert("channel".into(), self.thermal_channel.label().into());
        thermal_meta.insert("width".into(), thermal_frame.width.to_string());
        thermal_meta.insert("height".into(), thermal_frame.height.to_string());
        thermal_meta.insert(
            "min_temp_k".into(),
            format!("{:.2}", output.thermal_field.min_temp_k),
        );
        thermal_meta.insert(
            "max_temp_k".into(),
            format!("{:.2}", output.thermal_field.max_temp_k),
        );
        thermal_meta.insert(
            "max_von_mises_mpa".into(),
            format!("{:.2}", output.thermal_field.max_von_mises_pa / 1e6),
        );
        let thermal_id = doc.db.upsert(
            SIM_THERMAL_FRAME_URI,
            AssetKind::Texture,
            thermal_png,
            thermal_meta,
        );

        let _ = doc.db.add_dependency(json_id, report_id);
        let _ = doc.db.add_dependency(cfd_id, report_id);
        let _ = doc.db.add_dependency(thermal_id, report_id);

        let report_version = doc
            .db
            .get_by_uri(SIM_SUITE_REPORT_URI)
            .map(|r| r.version)
            .unwrap_or(1);
        let passed_count = output.report.passed_count();
        let total_ms = output.report.total_ms;

        self.last_output = Some(output);
        self.cfd_frame = Some(cfd_frame);
        self.thermal_frame = Some(thermal_frame);
        self.last_error = None;
        self.run_count += 1;

        Ok(SimSuiteRunReceipt {
            report_uri: SIM_SUITE_REPORT_URI.to_string(),
            json_uri: SIM_SUITE_JSON_URI.to_string(),
            cfd_frame_uri: SIM_CFD_FRAME_URI.to_string(),
            thermal_frame_uri: SIM_THERMAL_FRAME_URI.to_string(),
            report_version,
            passed_count,
            total_benchmarks: FaultTarget::ALL.len(),
            total_ms,
        })
    }

    /// Applies an interactive `SimSuiteAction` against the studio's `LiveDocument`.
    pub fn apply(
        &mut self,
        action: SimSuiteAction,
        doc: &mut LiveDocument,
    ) -> Result<String, String> {
        match action {
            SimSuiteAction::Toggle => {
                if self.visible() {
                    self.view = SimSuiteView::Hidden;
                    Ok("FEM beam".to_string())
                } else {
                    self.view = SimSuiteView::Overview;
                    Ok("Sim Suite ready (press RUN SUITE)".to_string())
                }
            }
            SimSuiteAction::RunSuite => {
                let receipt = self.run_suite(doc, None)?;
                if !self.visible() {
                    self.view = SimSuiteView::Overview;
                }
                Ok(format!(
                    "Sim Suite {}/{} PASSED ({:.1} ms)",
                    receipt.passed_count, receipt.total_benchmarks, receipt.total_ms
                ))
            }
            SimSuiteAction::SelectView(view) => {
                self.view = view;
                Ok(match view {
                    SimSuiteView::Hidden => "FEM beam".to_string(),
                    SimSuiteView::Overview => "Sim Suite Overview".to_string(),
                    SimSuiteView::CfdField => format!("CFD Field ({})", self.cfd_channel.label()),
                    SimSuiteView::MultiphysicsThermal => {
                        format!("Multiphysics ({})", self.thermal_channel.label())
                    }
                })
            }
            SimSuiteAction::CycleCfdChannel => {
                self.cfd_channel = self.cfd_channel.toggled();
                self.refresh_field_frames();
                Ok(format!("CFD channel: {}", self.cfd_channel.label()))
            }
            SimSuiteAction::CycleThermalChannel => {
                self.thermal_channel = self.thermal_channel.toggled();
                self.refresh_field_frames();
                Ok(format!("Thermal channel: {}", self.thermal_channel.label()))
            }
            SimSuiteAction::CycleActiveChannel => match self.view {
                SimSuiteView::MultiphysicsThermal => {
                    self.apply(SimSuiteAction::CycleThermalChannel, doc)
                }
                _ => self.apply(SimSuiteAction::CycleCfdChannel, doc),
            },
            SimSuiteAction::InjectFault(target) => {
                let _ = self.run_suite(doc, Some(target))?;
                Err(format!(
                    "injected fault for {target} unexpectedly succeeded"
                ))
            }
        }
    }
}

/// Hit-tests client coordinates `(x, y)` against the Simulation Suite overlay controls.
#[must_use]
pub fn hit(x: i32, y: i32) -> Option<SimSuiteAction> {
    if RUN_SUITE_BTN.contains(x, y) {
        Some(SimSuiteAction::RunSuite)
    } else if OVERVIEW_BTN.contains(x, y) {
        Some(SimSuiteAction::SelectView(SimSuiteView::Overview))
    } else if CFD_VIEW_BTN.contains(x, y) {
        Some(SimSuiteAction::SelectView(SimSuiteView::CfdField))
    } else if THERMAL_VIEW_BTN.contains(x, y) {
        Some(SimSuiteAction::SelectView(
            SimSuiteView::MultiphysicsThermal,
        ))
    } else if CHANNEL_BTN.contains(x, y) {
        Some(SimSuiteAction::CycleActiveChannel)
    } else if BACK_FEM_BTN.contains(x, y) {
        Some(SimSuiteAction::SelectView(SimSuiteView::Hidden))
    } else {
        None
    }
}

/// Renders the Simulation Suite overlay (dashboard, CFD field view, or Multiphysics thermal view)
/// directly into the studio's offscreen `StudioFramebuffer`.
pub fn present(fb: &mut StudioFramebuffer, panel: &SimSuitePanel, status: &str) {
    if !panel.visible() {
        return;
    }

    fb.fill_rect(0, 52, 1280, 668, rgb(14, 20, 30));
    fb.draw_text(32, 74, 2, "SIMULATION SUITE (4.8)", INK);
    let badge = if let Some(out) = panel.last_output() {
        format!(
            "RUN #{}  |  {}/{} PASSED  |  {:.1} ms",
            panel.run_count(),
            out.report.passed_count(),
            FaultTarget::ALL.len(),
            out.report.total_ms
        )
    } else {
        "NOT RUN YET  |  PRESS RUN SUITE".to_string()
    };
    fb.draw_text(
        32,
        104,
        1,
        &badge,
        if panel.last_output().is_some() {
            MINT
        } else {
            AMBER
        },
    );

    draw_button(fb, RUN_SUITE_BTN, "RUN SUITE", AMBER, true);
    draw_button(
        fb,
        OVERVIEW_BTN,
        "OVERVIEW",
        AMBER,
        panel.view() == SimSuiteView::Overview,
    );
    draw_button(
        fb,
        CFD_VIEW_BTN,
        "CFD FIELD",
        AMBER,
        panel.view() == SimSuiteView::CfdField,
    );
    draw_button(
        fb,
        THERMAL_VIEW_BTN,
        "MULTIPHYSICS",
        AMBER,
        panel.view() == SimSuiteView::MultiphysicsThermal,
    );
    let ch_label = match panel.view() {
        SimSuiteView::MultiphysicsThermal => panel.thermal_channel().label(),
        _ => panel.cfd_channel().label(),
    };
    draw_button(fb, CHANNEL_BTN, ch_label, AMBER, false);
    draw_button(fb, BACK_FEM_BTN, "FEM", AMBER, false);

    // Left column: 5-benchmark status & AssetDb records.
    fb.fill_rounded_rect(32, 128, 360, 556, 8, PANEL_BG);
    fb.stroke_rounded_rect(32, 128, 360, 556, 8, PANEL_BORDER);
    fb.draw_text(48, 144, 1, "BENCHMARK SUITE (5 SOLVERS)", AMBER);

    for (idx, target) in FaultTarget::ALL.iter().copied().enumerate() {
        let row_y = 172 + idx as i32 * 76;
        fb.fill_rounded_rect(44, row_y, 336, 66, 6, rgb(28, 36, 52));
        let res = panel
            .last_output()
            .and_then(|out| out.report.result_for(target));
        let (state_label, state_col) = match res {
            Some(r) if r.passed => (format!("PASS  {:.1} ms", r.duration_ms), MINT),
            Some(_) => ("FAIL".to_string(), CORAL),
            None => ("IDLE".to_string(), MUTED),
        };
        fb.draw_text(
            56,
            row_y + 10,
            1,
            &target.as_str().to_ascii_uppercase(),
            INK,
        );
        fb.draw_text(210, row_y + 10, 1, &state_label, state_col);
        let detail = res.map_or("Awaiting RUN SUITE", |r| r.summary.as_str());
        fb.draw_text(56, row_y + 30, 1, &truncate_chars(detail, 44), MUTED);
    }

    fb.draw_text(48, 566, 1, "ASSETDB ARTIFACTS", AMBER);
    fb.draw_text(48, 586, 1, SIM_SUITE_REPORT_URI, INK);
    fb.draw_text(48, 604, 1, SIM_CFD_FRAME_URI, INK);
    fb.draw_text(48, 622, 1, SIM_THERMAL_FRAME_URI, INK);
    if let Some(err) = panel.last_error() {
        fb.draw_text(48, 646, 1, &truncate_chars(err, 46), CORAL);
    } else {
        fb.draw_text(48, 646, 1, &truncate_chars(status, 46), MINT);
    }

    // Right main viewport area: CFD / Multiphysics field frames.
    fb.fill_rounded_rect(408, 128, 840, 556, 8, PANEL_BG);
    fb.stroke_rounded_rect(408, 128, 840, 556, 8, PANEL_BORDER);

    match panel.view() {
        SimSuiteView::Overview => render_overview_stage(fb, panel),
        SimSuiteView::CfdField => render_cfd_stage(fb, panel),
        SimSuiteView::MultiphysicsThermal => render_thermal_stage(fb, panel),
        SimSuiteView::Hidden => {}
    }
}

fn render_overview_stage(fb: &mut StudioFramebuffer, panel: &SimSuitePanel) {
    fb.draw_text(428, 144, 1, "CFD FIELD (2D MAC NAVIER-STOKES)", AMBER);
    fb.draw_text(840, 144, 1, "MULTIPHYSICS THERMAL (3D TET10)", AMBER);

    if let (Some(out), Some(cfd_frame), Some(thermal_frame)) = (
        panel.last_output(),
        panel.cfd_frame(),
        panel.thermal_frame(),
    ) {
        blit_rgba_scaled(fb, cfd_frame, 428, 168, 384, 384);
        fb.stroke_rounded_rect(428, 168, 384, 384, 2, PANEL_BORDER);
        draw_cfd_colorbar(fb, 428, 566, 384, 14);
        fb.draw_text(
            428,
            590,
            1,
            &format!(
                "Re={:.0}  {}x{}  div={:.2e}  |U|max={:.3}",
                out.cfd_field.re,
                out.cfd_field.nx,
                out.cfd_field.ny,
                out.cfd_field.max_div,
                out.cfd_field.max_speed
            ),
            INK,
        );

        blit_rgba_scaled(fb, thermal_frame, 840, 210, 384, 230);
        fb.stroke_rounded_rect(840, 210, 384, 230, 2, PANEL_BORDER);
        draw_thermal_colorbar(fb, 840, 456, 384, 14);
        fb.draw_text(
            840,
            482,
            1,
            &format!(
                "T: {:.1}K .. {:.1}K",
                out.thermal_field.min_temp_k, out.thermal_field.max_temp_k
            ),
            INK,
        );
        fb.draw_text(
            840,
            502,
            1,
            &format!(
                "Peak VM: {:.1} MPa   Disp: {:.3} mm",
                out.thermal_field.max_von_mises_pa / 1e6,
                out.thermal_field.max_disp_m * 1000.0
            ),
            INK,
        );
        fb.draw_text(
            840,
            522,
            1,
            &format!(
                "Heat gen: {:.2} W  In: [{:.2}, {:.2}] W",
                out.thermal_field.generated_w,
                out.thermal_field.heat_in_w[0],
                out.thermal_field.heat_in_w[1]
            ),
            MUTED,
        );
    } else {
        fb.draw_text(
            440,
            240,
            1,
            "Press RUN SUITE to execute all 5 benchmarks and render CFD + Thermal fields.",
            MUTED,
        );
    }
}

fn render_cfd_stage(fb: &mut StudioFramebuffer, panel: &SimSuitePanel) {
    fb.draw_text(
        428,
        144,
        1,
        &format!("CFD CAVITY FIELD  /  {}", panel.cfd_channel().label()),
        AMBER,
    );
    if let (Some(out), Some(frame)) = (panel.last_output(), panel.cfd_frame()) {
        blit_rgba_scaled(fb, frame, 428, 172, 460, 460);
        fb.stroke_rounded_rect(428, 172, 460, 460, 2, PANEL_BORDER);
        draw_cfd_colorbar(fb, 428, 646, 460, 14);

        let f = &out.cfd_field;
        let rx = 910;
        fb.draw_text(rx, 180, 1, "SOLVER TELEMETRY", AMBER);
        fb.draw_text(
            rx,
            206,
            1,
            &format!("Grid:      {} x {} MAC", f.nx, f.ny),
            INK,
        );
        fb.draw_text(rx, 228, 1, &format!("Reynolds:  Re = {:.1}", f.re), INK);
        fb.draw_text(
            rx,
            250,
            1,
            &format!("Lid speed: {:.2} m/s", f.lid_speed),
            INK,
        );
        fb.draw_text(rx, 272, 1, &format!("Steps:     {}", f.steps), INK);
        fb.draw_text(rx, 294, 1, &format!("Max div:   {:.3e}", f.max_div), MINT);
        fb.draw_text(
            rx,
            316,
            1,
            &format!("Max |U|:   {:.4} m/s", f.max_speed),
            INK,
        );
        fb.draw_text(
            rx,
            338,
            1,
            &format!("P range:   {:.3} .. {:.3}", f.min_pressure, f.max_pressure),
            INK,
        );
        fb.draw_text(rx, 374, 1, "Quiver arrows: velocity", MUTED);
        fb.draw_text(rx, 394, 1, "Top cyan edge: moving lid", MUTED);
    } else {
        fb.draw_text(
            428,
            220,
            1,
            "No CFD field yet. Press RUN SUITE to solve MacCavity.",
            MUTED,
        );
    }
}

fn render_thermal_stage(fb: &mut StudioFramebuffer, panel: &SimSuitePanel) {
    fb.draw_text(
        428,
        144,
        1,
        &format!(
            "MULTIPHYSICS THERMO-ELASTIC SLICE  /  {}",
            panel.thermal_channel().label()
        ),
        AMBER,
    );
    if let (Some(out), Some(frame)) = (panel.last_output(), panel.thermal_frame()) {
        blit_rgba_scaled(fb, frame, 428, 176, 620, 372);
        fb.stroke_rounded_rect(428, 176, 620, 372, 2, PANEL_BORDER);
        draw_thermal_colorbar(fb, 428, 566, 620, 14);

        let f = &out.thermal_field;
        fb.draw_text(
            428,
            596,
            1,
            &format!(
                "Grid: {}x{}x{} (z-slice {})  |  T: {:.2} K .. {:.2} K  |  Peak VM: {:.2} MPa",
                f.nx,
                f.ny,
                f.nz,
                f.slice_z,
                f.min_temp_k,
                f.max_temp_k,
                f.max_von_mises_pa / 1e6
            ),
            INK,
        );
        fb.draw_text(
            428,
            620,
            1,
            &format!(
                "Heat gen: {:.2} W  |  Heat in: [{:.2}, {:.2}] W  |  Axial Rx: [{:.0}, {:.0}] N",
                f.generated_w,
                f.heat_in_w[0],
                f.heat_in_w[1],
                f.axial_reactions_n[0],
                f.axial_reactions_n[1]
            ),
            MUTED,
        );
    } else {
        fb.draw_text(
            428,
            220,
            1,
            "No Multiphysics thermal field yet. Press RUN SUITE to solve ThermalBox.",
            MUTED,
        );
    }
}

/// Renders a real 2D `CfdFieldSnapshot` into a non-blank RGBA8 offscreen frame with
/// bilinear scalar field interpolation, moving-lid highlight, and velocity quiver arrows.
#[must_use]
pub fn render_cfd_field_rgba(
    field: &CfdFieldSnapshot,
    channel: CfdChannel,
    width: u32,
    height: u32,
) -> OffscreenFieldFrame {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    let mut rgba = vec![0u8; w * h * 4];

    let (values, vmin, vmax) = match channel {
        CfdChannel::Speed => (&field.speed, 0.0_f64, field.max_speed.max(1e-9)),
        CfdChannel::Pressure => (
            &field.pressure,
            field.min_pressure,
            if (field.max_pressure - field.min_pressure).abs() > 1e-12 {
                field.max_pressure
            } else {
                field.min_pressure + 1.0
            },
        ),
    };
    let span = (vmax - vmin).max(1e-12);

    for py in 0..h {
        // Flip y so j = ny - 1 (moving top lid) appears at the top of the image (py = 0).
        let fy = (1.0 - (py as f64 + 0.5) / h as f64) * (field.ny.saturating_sub(1) as f64);
        for px in 0..w {
            let fx = ((px as f64 + 0.5) / w as f64) * (field.nx.saturating_sub(1) as f64);
            let sample = sample_bilinear_grid(values, field.nx, field.ny, fx, fy);
            let t = ((sample - vmin) / span).clamp(0.0, 1.0) as f32;
            let [r, g, b] = cfd_colormap(t);
            let off = (py * w + px) * 4;
            rgba[off] = r;
            rgba[off + 1] = g;
            rgba[off + 2] = b;
            rgba[off + 3] = 255;
        }
    }

    // Highlight top moving lid boundary (y = ly).
    for py in 0..3.min(h) {
        for px in 0..w {
            set_rgba(&mut rgba, w, h, px as i32, py as i32, [110, 240, 255, 255]);
        }
    }

    // Draw velocity quiver arrows sampled directly from (u_center, v_center).
    let step_i = (field.nx / 12).max(1);
    let step_j = (field.ny / 12).max(1);
    let max_sp = field.max_speed.max(1e-6);
    let arrow_scale = (w.min(h) as f64 / 14.0).max(6.0);
    for j in (step_j / 2..field.ny).step_by(step_j) {
        for i in (step_i / 2..field.nx).step_by(step_i) {
            let idx = j * field.nx + i;
            let uc = field.u_center[idx];
            let vc = field.v_center[idx];
            let sp = field.speed[idx];
            if sp < 0.01 * max_sp {
                continue;
            }
            let x0 = ((i as f64 + 0.5) / field.nx as f64 * w as f64).round() as i32;
            let y0 = ((1.0 - (j as f64 + 0.5) / field.ny as f64) * h as f64).round() as i32;
            let len = (sp / max_sp).sqrt() * arrow_scale;
            let dx = (uc / sp * len).round() as i32;
            let dy = (-vc / sp * len).round() as i32;
            draw_line_rgba(
                &mut rgba,
                w,
                h,
                (x0, y0),
                (x0 + dx, y0 + dy),
                [248, 252, 255, 255],
            );
            set_rgba(&mut rgba, w, h, x0 + dx, y0 + dy, [255, 210, 80, 255]);
        }
    }

    OffscreenFieldFrame {
        width: w as u32,
        height: h as u32,
        rgba,
    }
}

/// Renders a real 3D `MultiphysicsThermalSnapshot` mid-plane slice into a non-blank RGBA8
/// offscreen frame with thermal ironbow colormap and real iso-contour overlays.
#[must_use]
pub fn render_multiphysics_thermal_rgba(
    field: &MultiphysicsThermalSnapshot,
    channel: ThermalChannel,
    width: u32,
    height: u32,
) -> OffscreenFieldFrame {
    let w = width.max(1) as usize;
    let h = height.max(1) as usize;
    let mut rgba = vec![0u8; w * h * 4];

    let gx = field.nx + 1;
    let gy = field.ny + 1;
    let (values, vmin, vmax) = match channel {
        ThermalChannel::TemperatureK => (
            &field.slice_temperatures_k,
            field.min_temp_k,
            field.max_temp_k,
        ),
        ThermalChannel::VonMisesPa => {
            let min_s = field
                .slice_von_mises_pa
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min);
            let max_s = field
                .slice_von_mises_pa
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
            (
                &field.slice_von_mises_pa,
                min_s,
                if (max_s - min_s).abs() > 1e-6 {
                    max_s
                } else {
                    min_s + 1.0
                },
            )
        }
    };
    let span = (vmax - vmin).max(1e-12);
    let levels = 8.0_f64;

    for py in 0..h {
        let fy = (1.0 - (py as f64 + 0.5) / h as f64) * (gy.saturating_sub(1) as f64);
        for px in 0..w {
            let fx = ((px as f64 + 0.5) / w as f64) * (gx.saturating_sub(1) as f64);
            let sample = sample_bilinear_grid(values, gx, gy, fx, fy);
            let norm = ((sample - vmin) / span).clamp(0.0, 1.0);
            let mut col = thermal_colormap(norm as f32);

            // Overlay crisp iso-contours where normalized level crosses an integer band.
            let band = norm * levels;
            let frac = (band - band.round()).abs();
            if frac < 0.035 && norm > 0.02 && norm < 0.98 {
                col = [
                    (u16::from(col[0]) / 3) as u8,
                    (u16::from(col[1]) / 3) as u8,
                    (u16::from(col[2]) / 3) as u8,
                ];
            }

            let off = (py * w + px) * 4;
            rgba[off] = col[0];
            rgba[off + 1] = col[1];
            rgba[off + 2] = col[2];
            rgba[off + 3] = 255;
        }
    }

    // Mark cold boundary (x = 0, left) in cool cyan and hot boundary (x = L, right) in bright amber.
    for py in 0..h {
        for dx in 0..3.min(w) {
            set_rgba(&mut rgba, w, h, dx as i32, py as i32, [92, 214, 255, 255]);
            set_rgba(
                &mut rgba,
                w,
                h,
                (w - 1 - dx) as i32,
                py as i32,
                [255, 224, 96, 255],
            );
        }
    }

    OffscreenFieldFrame {
        width: w as u32,
        height: h as u32,
        rgba,
    }
}

fn sample_bilinear_grid(values: &[f64], nx: usize, ny: usize, fx: f64, fy: f64) -> f64 {
    if values.is_empty() || nx == 0 || ny == 0 {
        return 0.0;
    }
    let x = fx.clamp(0.0, (nx - 1) as f64);
    let y = fy.clamp(0.0, (ny - 1) as f64);
    let i0 = x.floor() as usize;
    let j0 = y.floor() as usize;
    let i1 = (i0 + 1).min(nx - 1);
    let j1 = (j0 + 1).min(ny - 1);
    let tx = x - i0 as f64;
    let ty = y - j0 as f64;

    let v00 = values[j0 * nx + i0];
    let v10 = values[j0 * nx + i1];
    let v01 = values[j1 * nx + i0];
    let v11 = values[j1 * nx + i1];
    let bot = v00 * (1.0 - tx) + v10 * tx;
    let top = v01 * (1.0 - tx) + v11 * tx;
    bot * (1.0 - ty) + top * ty
}

fn cfd_colormap(t: f32) -> [u8; 3] {
    let stops: [[f32; 3]; 5] = [
        [15.0, 26.0, 74.0],
        [24.0, 128.0, 188.0],
        [46.0, 208.0, 168.0],
        [246.0, 212.0, 68.0],
        [228.0, 56.0, 48.0],
    ];
    sample_ramp(&stops, t)
}

fn thermal_colormap(t: f32) -> [u8; 3] {
    let stops: [[f32; 3]; 5] = [
        [20.0, 14.0, 62.0],
        [114.0, 30.0, 128.0],
        [206.0, 66.0, 72.0],
        [248.0, 152.0, 34.0],
        [254.0, 246.0, 182.0],
    ];
    sample_ramp(&stops, t)
}

fn sample_ramp(stops: &[[f32; 3]; 5], t: f32) -> [u8; 3] {
    let u = t.clamp(0.0, 1.0) * (stops.len() - 1) as f32;
    let idx = (u as usize).min(stops.len() - 2);
    let frac = u - idx as f32;
    std::array::from_fn(|c| {
        (stops[idx][c] + (stops[idx + 1][c] - stops[idx][c]) * frac)
            .round()
            .clamp(0.0, 255.0) as u8
    })
}

fn set_rgba(buf: &mut [u8], w: usize, h: usize, x: i32, y: i32, col: [u8; 4]) {
    if x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h {
        let off = (y as usize * w + x as usize) * 4;
        buf[off..off + 4].copy_from_slice(&col);
    }
}

fn draw_line_rgba(
    buf: &mut [u8],
    w: usize,
    h: usize,
    start: (i32, i32),
    end: (i32, i32),
    col: [u8; 4],
) {
    let (mut x0, mut y0) = start;
    let (x1, y1) = end;
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        set_rgba(buf, w, h, x0, y0, col);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

fn blit_rgba_scaled(
    fb: &mut StudioFramebuffer,
    frame: &OffscreenFieldFrame,
    dst_x: i32,
    dst_y: i32,
    dst_w: i32,
    dst_h: i32,
) {
    if frame.width == 0 || frame.height == 0 || dst_w <= 0 || dst_h <= 0 {
        return;
    }
    let fb_w = fb.width();
    let fb_h = fb.height();
    let pixels = fb.pixels_mut();
    for dy in 0..dst_h {
        let py = dst_y + dy;
        if py < 0 || py as usize >= fb_h {
            continue;
        }
        let sy =
            ((dy as usize * frame.height as usize) / dst_h as usize).min(frame.height as usize - 1);
        for dx in 0..dst_w {
            let px = dst_x + dx;
            if px < 0 || px as usize >= fb_w {
                continue;
            }
            let sx = ((dx as usize * frame.width as usize) / dst_w as usize)
                .min(frame.width as usize - 1);
            let off = (sy * frame.width as usize + sx) * 4;
            pixels[py as usize * fb_w + px as usize] =
                rgb(frame.rgba[off], frame.rgba[off + 1], frame.rgba[off + 2]);
        }
    }
}

fn draw_cfd_colorbar(fb: &mut StudioFramebuffer, x: i32, y: i32, w: i32, h: i32) {
    for i in 0..w {
        let t = i as f32 / (w - 1).max(1) as f32;
        let [r, g, b] = cfd_colormap(t);
        fb.fill_rect(x + i, y, 1, h, rgb(r, g, b));
    }
}

fn draw_thermal_colorbar(fb: &mut StudioFramebuffer, x: i32, y: i32, w: i32, h: i32) {
    for i in 0..w {
        let t = i as f32 / (w - 1).max(1) as f32;
        let [r, g, b] = thermal_colormap(t);
        fb.fill_rect(x + i, y, 1, h, rgb(r, g, b));
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn build_suite_json_with_fields(out: &SuiteRunOutput) -> String {
    let base = out.report.to_json();
    let trimmed = base.trim_end();
    let body = trimmed.strip_suffix('}').unwrap_or(trimmed).trim_end();
    format!(
        "{body},\n  \"cfd_field\": {{\n    \"nx\": {},\n    \"ny\": {},\n    \"re\": {:.3},\n    \"steps\": {},\n    \"max_div\": {:.6e},\n    \"max_speed\": {:.6}\n  }},\n  \"multiphysics_thermal\": {{\n    \"nx\": {},\n    \"ny\": {},\n    \"nz\": {},\n    \"min_temp_k\": {:.4},\n    \"max_temp_k\": {:.4},\n    \"max_von_mises_pa\": {:.3},\n    \"max_disp_m\": {:.6e}\n  }}\n}}\n",
        out.cfd_field.nx,
        out.cfd_field.ny,
        out.cfd_field.re,
        out.cfd_field.steps,
        out.cfd_field.max_div,
        out.cfd_field.max_speed,
        out.thermal_field.nx,
        out.thermal_field.ny,
        out.thermal_field.nz,
        out.thermal_field.min_temp_k,
        out.thermal_field.max_temp_k,
        out.thermal_field.max_von_mises_pa,
        out.thermal_field.max_disp_m,
    )
}
