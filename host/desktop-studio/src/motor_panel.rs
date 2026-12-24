//! Sim's sampled motor tab uses a separate canonical .bsg diagram file.
//! A run always starts from rest. Only a passing run can be shown or saved.

use crate::modes_ui::{UiRect, draw_button, resolve_scratch_file};
use crate::path_requests::{OwnedFile, check_owned_file, cleanup_owned_file};
use crate::viewport::{ClipRect, StudioFramebuffer, rgb};
use block_sim::motor::{MAX_BYTES, MotorDiagram, Sample, Scope, Trace};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotorAction {
    Toggle,
    Target(i8),
    Kp(i8),
    Ki(i8),
    Kd(i8),
    Scope,
    Run,
    Save,
    Open,
    /// Toggle the multi-channel scope overlay (speed, error and voltage).
    Overlay,
    /// Write the shown scope channels to scratch / motor-scope.csv.
    ExportCsv,
}
use MotorAction as A;

/// Overlay channels: signal, CSV column name, plot colour.
pub const OVERLAY_CHANNELS: [(Scope, &str, u32); 3] = [
    (Scope::Speed, "speed_rad_s", LINE),
    (Scope::Error, "error_rad_s", rgb(255, 92, 160)),
    (Scope::Voltage, "voltage_v", rgb(191, 141, 255)),
];

fn channel_name(scope: Scope) -> &'static str {
    OVERLAY_CHANNELS
        .iter()
        .find(|c| c.0 == scope)
        .map_or("scope", |c| c.1)
}

fn channel_value(s: &Sample, scope: Scope) -> f64 {
    match scope {
        Scope::Speed => s.speed_rad_s,
        Scope::Error => s.error_rad_s,
        Scope::Voltage => s.voltage_v,
    }
}

#[derive(Clone, Debug, Default)]
pub struct MotorPanel {
    shown: bool,
    diagram: Option<MotorDiagram>,
    trace: Option<Arc<Trace>>,
    saved: Option<(PathBuf, String)>,
    overlay: bool,
}

fn read(path: &Path) -> std::io::Result<String> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::other("expected regular motor file"));
    }
    let mut text = String::new();
    File::open(path)?
        .take(MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_BYTES {
        return Err(std::io::Error::other("motor file too large"));
    }
    Ok(text)
}

impl MotorPanel {
    pub fn visible(&self) -> bool {
        self.shown
    }
    /// The diagram differs from its file, or from a new diagram when it
    /// was never opened or saved.
    pub fn dirty(&self) -> bool {
        let Some(diagram) = &self.diagram else {
            return false;
        };
        let saved = match &self.saved {
            Some((_, text)) => Some(text.clone()),
            None => MotorDiagram::new().and_then(|fresh| fresh.write()).ok(),
        };
        diagram.write().ok() != saved
    }

    pub fn diagram(&self) -> Option<&MotorDiagram> {
        self.diagram.as_ref()
    }
    pub fn trace(&self) -> Option<&Trace> {
        self.trace.as_deref()
    }
    /// Whether the scope shows every overlay channel instead of the wired one.
    pub fn overlay(&self) -> bool {
        self.overlay
    }
    pub fn set_overlay(&mut self, on: bool) {
        self.overlay = on;
    }

    /// Channels the scope shows: all overlay channels, or the wired one.
    pub fn shown_channels(&self) -> Vec<Scope> {
        match (&self.diagram, self.overlay) {
            (_, true) => OVERLAY_CHANNELS.iter().map(|c| c.0).collect(),
            (Some(d), false) => vec![d.scope()],
            (None, false) => Vec::new(),
        }
    }

    /// CSV of the passing trace: header `t_s,<channel>...`, one row per sample.
    pub fn scope_csv(&self) -> Result<String, String> {
        let trace = self.trace().ok_or("no passing run to export")?;
        let channels = self.shown_channels();
        let times: Vec<_> = trace.samples.iter().map(|s| s.t_s).collect();
        let columns: Vec<Vec<f64>> = channels
            .iter()
            .map(|&c| trace.samples.iter().map(|s| channel_value(s, c)).collect())
            .collect();
        let named: Vec<_> = channels
            .iter()
            .zip(&columns)
            .map(|(&c, v)| (channel_name(c), v.as_slice()))
            .collect();
        Ok(block_sim::graph_bridge::csv(&times, &named))
    }

    /// Write [`Self::scope_csv`] to `path` through a temporary file.
    pub fn export_csv(&self, path: &Path) -> Result<(), String> {
        let text = self.scope_csv()?;
        let write = || -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let tmp = path.with_file_name(format!(".motor-csv-{}.tmp", std::process::id()));
            let mut file = File::create_new(&tmp)?;
            let written = file
                .write_all(text.as_bytes())
                .and_then(|()| file.sync_all());
            let owner = OwnedFile::from_file(&file)?;
            written
                .and_then(|()| check_owned_file(&tmp, &owner))
                .and_then(|()| fs::rename(&tmp, path))
                .inspect_err(|_| cleanup_owned_file(&tmp, &owner))
        };
        write().map_err(|e| format!("export scope csv: {e}"))
    }

    pub fn open(&mut self, path: &Path) -> Result<(), String> {
        let text = read(path).map_err(|e| format!("open motor: {e}"))?;
        let diagram = MotorDiagram::open(&text)?;
        let trace = diagram.run()?;
        self.diagram = Some(diagram);
        self.trace = Some(Arc::new(trace));
        self.saved = Some((path.to_owned(), text));
        self.shown = true;
        Ok(())
    }

    pub fn save(&mut self, path: &Path) -> Result<(), String> {
        let diagram = self.diagram().ok_or("no motor diagram")?;
        if self.trace.is_none() {
            diagram.run()?;
        }
        let text = diagram.write()?;
        let write = || -> std::io::Result<()> {
            match read(path) {
                Ok(old) if old == text => return Ok(()),
                Ok(old)
                    if self
                        .saved
                        .as_ref()
                        .is_some_and(|(p, s)| p == path && *s == old) => {}
                Ok(_) => return Err(std::io::Error::other("motor file changed, open first")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let tmp = path.with_file_name(format!(".motor-{}.tmp", std::process::id()));
            let mut file = File::create_new(&tmp)?;
            let result = file
                .write_all(text.as_bytes())
                .and_then(|()| file.sync_all());
            drop(file);
            result
                .and_then(|()| fs::rename(&tmp, path))
                .inspect_err(|_| {
                    let _ = fs::remove_file(&tmp);
                })
        };
        write().map_err(|e| format!("save motor: {e}"))?;
        self.saved = Some((path.to_owned(), text));
        Ok(())
    }

    pub(crate) fn apply(&mut self, action: A) -> Result<String, String> {
        if action == A::Toggle {
            if self.diagram.is_none() {
                self.diagram = Some(MotorDiagram::new()?);
            }
            self.shown = !self.shown;
            return Ok(if self.shown {
                "Sampled motor, 1 ms, from rest"
            } else {
                "FEM beam"
            }
            .into());
        }
        if !self.shown {
            return Err("switch to Motor first".into());
        }
        match action {
            A::Overlay => {
                self.overlay = !self.overlay;
                return Ok(if self.overlay {
                    "Scope overlay: speed, error, voltage"
                } else {
                    "Scope shows the wired signal"
                }
                .into());
            }
            A::ExportCsv => {
                self.export_csv(&resolve_scratch_file("motor-scope.csv"))?;
                return Ok("Exported motor-scope.csv".into());
            }
            _ => {}
        }
        let diagram = self.diagram.as_mut().ok_or("no motor diagram")?;
        match action {
            A::Run => {
                self.trace = None;
                self.trace = Some(Arc::new(diagram.run()?));
                return Ok("Tracking passed over 4 s".into());
            }
            A::Open => {
                self.open(&resolve_scratch_file("motor.bsg"))?;
                return Ok("Opened and ran motor.bsg".into());
            }
            A::Save => {
                self.save(&resolve_scratch_file("motor.bsg"))?;
                return Ok("Saved motor.bsg".into());
            }
            A::Scope => diagram.connect(match diagram.scope() {
                Scope::Speed => Scope::Error,
                Scope::Error => Scope::Voltage,
                Scope::Voltage => Scope::Speed,
            })?,
            _ => {
                let mut t = diagram.tuning();
                let (slot, step, n) = match action {
                    A::Target(n) => (&mut t.target_rad_s, 10., n),
                    A::Kp(n) => (&mut t.kp, 0.2, n),
                    A::Ki(n) => (&mut t.ki, 0.2, n),
                    A::Kd(n) => (&mut t.kd, 0.005, n),
                    _ => unreachable!(),
                };
                if !matches!(n, -1 | 1) {
                    return Err("use one tuning step".into());
                }
                *slot = ((*slot + f64::from(n) * step) * 1e9).round() / 1e9;
                diagram.tune(t)?;
            }
        }
        self.trace = None;
        Ok("Diagram changed, run again".into())
    }
}

pub(crate) const TOGGLE: UiRect = UiRect::new(232, 142, 78, 22);
const SCOPE: UiRect = UiRect::new(32, 276, 144, 20);
const RUN: UiRect = UiRect::new(182, 276, 128, 20);
const SAVE: UiRect = UiRect::new(32, 300, 144, 20);
const OPEN: UiRect = UiRect::new(182, 300, 128, 20);
const ADJUST: [fn(i8) -> A; 4] = [A::Target, A::Kp, A::Ki, A::Kd];

fn button(row: usize, n: i8) -> UiRect {
    UiRect::new(if n < 0 { 232 } else { 274 }, 172 + 26 * row as i32, 36, 20)
}

pub(crate) fn hit(x: i32, y: i32) -> Option<A> {
    for (rect, action) in [
        (TOGGLE, A::Toggle),
        (SCOPE, A::Scope),
        (RUN, A::Run),
        (SAVE, A::Save),
        (OPEN, A::Open),
    ] {
        if rect.contains(x, y) {
            return Some(action);
        }
    }
    for (row, adjust) in ADJUST.into_iter().enumerate() {
        for n in [-1, 1] {
            if button(row, n).contains(x, y) {
                return Some(adjust(n));
            }
        }
    }
    None
}

const INK: u32 = rgb(220, 230, 246);
const LINE: u32 = rgb(85, 218, 205);

pub(crate) fn controls(fb: &mut StudioFramebuffer, p: &MotorPanel, status: &str, accent: u32) {
    let Some(d) = p.diagram() else { return };
    let t = d.tuning();
    fb.draw_text(32, 149, 1, "DC MOTOR  /  PID", INK);
    draw_button(fb, TOGGLE, "FEM", accent, false);
    for (row, label) in [
        format!("Target  {} rad/s", t.target_rad_s),
        format!("Kp      {} V s/rad", t.kp),
        format!("Ki      {} V/rad", t.ki),
        format!("Kd      {} V s2/rad", t.kd),
    ]
    .iter()
    .enumerate()
    {
        fb.draw_text(32, 179 + row as i32 * 26, 1, &limit(label, 31), INK);
        draw_button(fb, button(row, -1), "-", accent, false);
        draw_button(fb, button(row, 1), "+", accent, false);
    }
    draw_button(fb, SCOPE, &format!("Wire: {:?}", d.scope()), accent, false);
    draw_button(fb, RUN, "RUN  [R]", accent, true);
    draw_button(fb, SAVE, "SAVE", accent, false);
    draw_button(fb, OPEN, "OPEN", accent, false);
    let label = if status.starts_with("Motor error") {
        "Motor error. See details below.".into()
    } else {
        limit(status, 44)
    };
    fb.draw_text(32, 326, 1, &label, accent);
}
fn limit(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

pub(crate) fn inspector(fb: &mut StudioFramebuffer, p: &MotorPanel, status: &str, accent: u32) {
    let Some(d) = p.diagram() else { return };
    let edge = rgb(106, 129, 154);
    let selected = match d.scope() {
        Scope::Speed => "STATE",
        Scope::Error => "ERROR",
        Scope::Voltage => "PID",
    };
    fb.fill_rect(62, 370, 216, 1, edge);
    fb.fill_rect(278, 370, 1, 34, edge);
    fb.fill_rect(132, 403, 147, 1, edge);
    fb.fill_rect(132, 382, 1, 22, edge);
    for x in [91, 163, 235] {
        fb.draw_text(x, 366, 1, ">", INK);
    }
    fb.draw_text(129, 383, 1, "^", INK);
    for (x, y, label) in [
        (32, 359, "STEP"),
        (104, 359, "ERROR"),
        (176, 359, "PID"),
        (248, 359, "MOTOR"),
        (176, 392, "STATE"),
    ] {
        let border = if label == selected { LINE } else { edge };
        fb.fill_rounded_rect(x, y, 56, 22, 4, rgb(32, 39, 54));
        fb.stroke_rounded_rect(x, y, 56, 22, 4, border);
        let center = x + 28 - fb.measure_text_w(label, 1) / 2;
        fb.draw_text(
            center,
            y + 7,
            1,
            label,
            if label == selected { LINE } else { INK },
        );
    }
    fb.draw_text(
        32,
        422,
        1,
        &format!("{:?} -> Scope   /   State delay 1 ms", d.scope()),
        LINE,
    );
    fb.draw_text(32, 449, 1, "Quick file in scratch / motor.bsg", INK);
    fb.draw_text(32, 470, 1, "Step 10-200    Drive +/-48 V", INK);
    fb.draw_text(32, 489, 1, "P 0-5    I 0-10    D 0-0.1", INK);
    fb.draw_text(32, 518, 1, "TRACKING LIMITS", accent);
    fb.draw_text(32, 539, 1, "Overshoot <=10%   Settle 2% by 3.5 s", INK);
    fb.draw_text(32, 557, 1, "Last 0.5 s  <=0.5% error, <=1 V/tick", INK);
    if let Some(r) = p.trace() {
        fb.draw_text(
            32,
            584,
            1,
            &format!(
                "Peak +{:.2}%   Tail {:.3}%",
                r.overshoot * 100.,
                r.steady_error * 100.
            ),
            LINE,
        );
        fb.draw_text(32, 604, 1, &format!("Settle {:.3} s", r.settled_s), LINE);
    }
    if status.starts_with("Motor error") {
        for (i, line) in status
            .chars()
            .take(164)
            .collect::<Vec<_>>()
            .chunks(41)
            .enumerate()
        {
            fb.draw_text(
                32,
                614 + 12 * i as i32,
                1,
                &line.iter().collect::<String>(),
                rgb(255, 154, 122),
            );
        }
    }
}

pub(crate) fn plot(fb: &mut StudioFramebuffer, p: &MotorPanel, rect: UiRect, accent: u32) {
    let Some(d) = p.diagram() else { return };
    if p.overlay() {
        return plot_overlay(fb, p, rect, accent);
    }
    let (x, y, w, h) = (rect.x, rect.y, rect.w, rect.h);
    let units = if d.scope() == Scope::Voltage {
        "V"
    } else {
        "rad/s"
    };
    fb.draw_text(
        x + 18,
        y + 17,
        1,
        &format!(
            "SCOPE   /   {:?} ({units})      0 - 4 s      1 kHz",
            d.scope()
        ),
        INK,
    );
    let Some(r) = p.trace() else {
        fb.draw_text(
            x + 18,
            y + 62,
            1,
            "No current samples. Press RUN to simulate.",
            accent,
        );
        return;
    };
    let reference = if d.scope() == Scope::Speed {
        d.tuning().target_rad_s
    } else {
        0.
    };
    fb.fill_rect(x + w - 242, y + 20, 26, 2, LINE);
    fb.draw_text(x + w - 208, y + 17, 1, "Measured", INK);
    fb.fill_rect(x + w - 124, y + 20, 26, 2, accent);
    fb.draw_text(
        x + w - 90,
        y + 17,
        1,
        if d.scope() == Scope::Speed {
            "Target"
        } else {
            "Zero"
        },
        INK,
    );
    let low = r.samples.iter().map(|s| s.scope).fold(0., f64::min);
    let high = r.samples.iter().map(|s| s.scope).fold(reference, f64::max);
    let span = (high - low).max(1.);
    let low = low - 0.04 * span;
    let span = 1.08 * span;
    let clip = ClipRect {
        x0: x + 66,
        x1: x + w - 26,
        y0: y + 68,
        y1: y + h - 62,
    };
    let px = |t: f64| clip.x0 + ((clip.x1 - clip.x0 - 1) as f64 * t / 4.).round() as i32;
    let py =
        |v: f64| clip.y1 - 1 - ((clip.y1 - clip.y0 - 1) as f64 * (v - low) / span).round() as i32;
    for k in 0..=4 {
        let u = px(k as f64);
        let level = low + span * k as f64 / 4.;
        fb.fill_rect(u, clip.y0, 1, clip.y1 - clip.y0, rgb(47, 61, 80));
        fb.fill_rect(clip.x0, py(level), clip.x1 - clip.x0, 1, rgb(47, 61, 80));
        fb.draw_text(u - 4, clip.y1 + 11, 1, &format!("{k}s"), INK);
        fb.draw_text(x + 12, py(level) - 3, 1, &format!("{level:.1}"), INK);
    }
    fb.fill_rect(clip.x0, py(reference), clip.x1 - clip.x0, 1, accent);
    let mut points: Vec<_> = r
        .samples
        .iter()
        .map(|s| (px(s.t_s) as f32 + 0.5, py(s.scope) as f32 + 0.5))
        .collect();
    points.dedup();
    fb.stroke_polygon_clipped(&points, false, 2.5, LINE, clip);
    let last = r.samples.last().unwrap();
    fb.draw_text(
        x + 18,
        y + h - 24,
        1,
        &format!(
            "Final {:.4} {units}   /   target {} rad/s   /   final error {:.4} rad/s",
            last.scope,
            d.tuning().target_rad_s,
            last.error_rad_s
        ),
        LINE,
    );
}

/// Every overlay channel on one shared axis, each in its own colour.
fn plot_overlay(fb: &mut StudioFramebuffer, p: &MotorPanel, rect: UiRect, accent: u32) {
    let (x, y, w, h) = (rect.x, rect.y, rect.w, rect.h);
    fb.draw_text(
        x + 18,
        y + 17,
        1,
        "SCOPE OVERLAY   /   rad/s and V      0 - 4 s      1 kHz",
        INK,
    );
    let Some(r) = p.trace() else {
        fb.draw_text(
            x + 18,
            y + 62,
            1,
            "No current samples. Press RUN to simulate.",
            accent,
        );
        return;
    };
    for (i, (_, name, colour)) in OVERLAY_CHANNELS.iter().enumerate() {
        let lx = x + w - 380 + 124 * i as i32;
        fb.fill_rect(lx, y + 20, 26, 2, *colour);
        fb.draw_text(lx + 32, y + 17, 1, name, INK);
    }
    let values = |c: Scope| r.samples.iter().map(move |s| channel_value(s, c));
    let low = OVERLAY_CHANNELS
        .iter()
        .flat_map(|c| values(c.0))
        .fold(0., f64::min);
    let high = OVERLAY_CHANNELS
        .iter()
        .flat_map(|c| values(c.0))
        .fold(0., f64::max);
    let span = (high - low).max(1.);
    let low = low - 0.04 * span;
    let span = 1.08 * span;
    let clip = ClipRect {
        x0: x + 66,
        x1: x + w - 26,
        y0: y + 68,
        y1: y + h - 62,
    };
    let px = |t: f64| clip.x0 + ((clip.x1 - clip.x0 - 1) as f64 * t / 4.).round() as i32;
    let py =
        |v: f64| clip.y1 - 1 - ((clip.y1 - clip.y0 - 1) as f64 * (v - low) / span).round() as i32;
    for k in 0..=4 {
        let u = px(k as f64);
        let level = low + span * k as f64 / 4.;
        fb.fill_rect(u, clip.y0, 1, clip.y1 - clip.y0, rgb(47, 61, 80));
        fb.fill_rect(clip.x0, py(level), clip.x1 - clip.x0, 1, rgb(47, 61, 80));
        fb.draw_text(u - 4, clip.y1 + 11, 1, &format!("{k}s"), INK);
        fb.draw_text(x + 12, py(level) - 3, 1, &format!("{level:.1}"), INK);
    }
    fb.fill_rect(clip.x0, py(0.), clip.x1 - clip.x0, 1, accent);
    for &(scope, _, colour) in &OVERLAY_CHANNELS {
        let mut points: Vec<_> = r
            .samples
            .iter()
            .map(|s| {
                (
                    px(s.t_s) as f32 + 0.5,
                    py(channel_value(s, scope)) as f32 + 0.5,
                )
            })
            .collect();
        points.dedup();
        fb.stroke_polygon_clipped(&points, false, 2.5, colour, clip);
    }
    let last = r.samples.last().unwrap();
    fb.draw_text(
        x + 18,
        y + h - 24,
        1,
        &format!(
            "Final speed {:.4} rad/s   /   error {:.4} rad/s   /   drive {:.4} V",
            last.speed_rad_s, last.error_rad_s, last.voltage_v
        ),
        LINE,
    );
}
