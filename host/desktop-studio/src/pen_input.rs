//! One pointer owns a gesture. Live and replayed samples use the same Studio dispatch.
use crate::DesktopStudioApp;
use crate::modes_ui::{IMG_CANVAS_RECT, UiRect};
use crate::studio_shell::StudioId;
use crate::win32_host::HostEvent;
use raster::brush_engine::lag::{LagError, LagSample};
use raster::paint::StylusDab;
use window_input::latency::Clock;
use window_input::pen::{PenPhase, PenSample};

/// Clamps a `(tilt_x, tilt_y)` degree pair radially onto the 90-degree tilt disk
/// required by `raster::brush_engine::pressure::TiltEllipse`.
#[must_use]
pub fn normalize_pen_tilt_degrees(tilt_x: i16, tilt_y: i16) -> (f32, f32) {
    let tx = f64::from(tilt_x.clamp(-90, 90));
    let ty = f64::from(tilt_y.clamp(-90, 90));
    let mag = tx.hypot(ty);
    if mag > 90.0 {
        let scale = 90.0 / mag;
        ((tx * scale) as f32, (ty * scale) as f32)
    } else {
        (tx as f32, ty as f32)
    }
}

/// Maps a [`PenSample`] inside `canvas_rect` to a [`StylusDab`] in document pixel
/// coordinates (`0..doc_width`, `0..doc_height`), preserving pressure and tilt.
///
/// Returns `None` if the sample is invalid, outside `canvas_rect`, or if the
/// target rect/document has zero extent.
#[must_use]
pub fn pen_sample_to_stylus_dab(
    sample: PenSample,
    canvas_rect: UiRect,
    doc_width: u32,
    doc_height: u32,
    rotation_deg: f32,
) -> Option<StylusDab> {
    if !sample.valid()
        || canvas_rect.w <= 0
        || canvas_rect.h <= 0
        || doc_width == 0
        || doc_height == 0
        || !canvas_rect.contains(sample.x, sample.y)
    {
        return None;
    }
    let u = if canvas_rect.w == 1 {
        0.0
    } else {
        (sample.x - canvas_rect.x) as f64 / (canvas_rect.w - 1) as f64
    };
    let v = if canvas_rect.h == 1 {
        0.0
    } else {
        (sample.y - canvas_rect.y) as f64 / (canvas_rect.h - 1) as f64
    };
    let cx = (u.clamp(0.0, 1.0) * f64::from(doc_width - 1)).min(f64::from(doc_width - 1));
    let cy = (v.clamp(0.0, 1.0) * f64::from(doc_height - 1)).min(f64::from(doc_height - 1));
    let (tilt_x, tilt_y) = normalize_pen_tilt_degrees(sample.tilt_x, sample.tilt_y);
    let rotation = if rotation_deg.is_finite() {
        rotation_deg.rem_euclid(360.0).min(359.0)
    } else {
        0.0
    };
    Some(StylusDab::new(
        [cx, cy],
        sample.pressure,
        tilt_x,
        tilt_y,
        rotation,
    ))
}

/// Maps a [`PenSample`] inside `canvas_rect` to a [`StylusDab`] using the sample's own
/// `rotation` field (from GAP-05 pen rotation support).
#[must_use]
pub fn pen_sample_to_stylus_dab_auto(
    sample: PenSample,
    canvas_rect: UiRect,
    doc_width: u32,
    doc_height: u32,
) -> Option<StylusDab> {
    pen_sample_to_stylus_dab(
        sample,
        canvas_rect,
        doc_width,
        doc_height,
        f32::from(sample.rotation),
    )
}

/// Converts a [`PaintedSample`] (`t0_input_us`, `t1_raster_us`) plus a display
/// presentation timestamp (`t2_present_us`) into a validated `brush_engine::lag::LagSample`.
pub fn painted_sample_to_lag(
    painted: PaintedSample,
    present_us: u64,
) -> Result<LagSample, LagError> {
    LagSample::new(painted.sample.t0_us, painted.painted_us, present_us)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaintedSample {
    pub sample: PenSample,
    /// The dab and its asset update have returned. This is not a display timestamp.
    pub painted_us: u64,
}

#[derive(Default)]
pub(crate) struct PointerState {
    pen: Option<PenSample>,
    pub(crate) painting: bool,
}

impl PointerState {
    pub(crate) fn active_pen(&self) -> Option<PenSample> {
        self.pen
    }
}

impl DesktopStudioApp {
    /// Replay only the painted dabs onto a matching canvas with the same brush settings.
    /// The CSV has no hover, button or lift events. Down and EOF delimit undo groups.
    pub fn replay_paint_trace(&mut self, text: &str) -> Result<usize, String> {
        if self.active_studio != StudioId::ImageTexture
            || self.pointer.pen.is_some()
            || self.pointer.painting
        {
            return Err("replay needs an idle image canvas".into());
        }
        let mut lines = text.lines();
        if lines.next() != Some(crate::session::PAINT_TRACE_HEADER) {
            return Err("expected a v2 paint trace".into());
        }
        let mut dabs = Vec::new();
        let mut last: Option<PenSample> = None;
        for row in lines {
            let Some((dab, _)) = crate::session::decode_paint_row(row)? else {
                continue;
            };
            let p = dab.sample;
            if !IMG_CANVAS_RECT.contains(p.x, p.y)
                || (p.phase == PenPhase::Move
                    && last.is_none_or(|prev| prev.id != p.id || prev.t0_us > p.t0_us))
            {
                return Err("invalid paint trace coordinates or contact sequence".into());
            }
            last = Some(p);
            dabs.push(p);
        }
        if dabs.is_empty() {
            return Err("paint trace contains no dabs".into());
        }
        for &sample in &dabs {
            if sample.phase == PenPhase::Down {
                self.release_pointer();
            }
            if let Err(error) = self.route_pen(sample) {
                self.release_pointer();
                return Err(error);
            }
        }
        self.release_pointer();
        Ok(dabs.len())
    }

    /// Use the same window clock for sampling, painting, and presentation.
    pub fn handle_timed_event(
        &mut self,
        ev: HostEvent,
        clock: &impl Clock,
    ) -> Result<(bool, Option<PaintedSample>), String> {
        let (keep_running, dab) = self.route_pointer(ev)?;
        let painted = dab.map(|sample| PaintedSample {
            sample,
            painted_us: clock.now_us(),
        });
        Ok((keep_running, painted))
    }

    /// The interactive window's entry point. A failed action or a bad input
    /// sample becomes status text and the window stays open with every draft.
    /// Scripts, replay and smoke runs use the fallible entry points instead.
    pub fn handle_window_event(
        &mut self,
        ev: HostEvent,
        clock: &impl Clock,
    ) -> (bool, Option<PaintedSample>) {
        match self.handle_timed_event(ev, clock) {
            Ok(handled) => handled,
            Err(message) => {
                // Drop the failed gesture so its remaining motion is ignored.
                if matches!(
                    ev,
                    HostEvent::Pen(_)
                        | HostEvent::ViewportPointerDown { .. }
                        | HostEvent::ViewportPointerDrag { .. }
                ) {
                    self.release_pointer();
                }
                let what = match ev {
                    HostEvent::Pen(_) => "Pen input failed",
                    HostEvent::RunPreset => "Preset failed",
                    HostEvent::SaveLevel => "Save failed",
                    HostEvent::PackagePortableGame | HostEvent::ExportAndPlayLevel => {
                        "Export failed"
                    }
                    _ => "Action failed",
                };
                self.show_ui_error(what, &message);
                (true, None)
            }
        }
    }

    pub fn handle_event(&mut self, ev: HostEvent) -> Result<bool, String> {
        self.route_pointer(ev).map(|(keep_running, _)| keep_running)
    }

    /// Records a validated `t0 -> t1 -> t2` lag sample onto the active multi-layer
    /// `ImageDocument` (returns `Ok(None)` when multi-layer mode is inactive).
    pub fn record_image_doc_present_lag(
        &mut self,
        painted: PaintedSample,
        present_us: u64,
    ) -> Result<Option<LagSample>, LagError> {
        let Some(doc) = self.workspace.interactive.image_doc.as_mut() else {
            return Ok(None);
        };
        doc.record_painted_lag(painted, present_us).map(Some)
    }

    pub(crate) fn flush_pending_paint(&mut self) -> Result<Option<u64>, String> {
        if !self.workspace.interactive.paint.has_pending_commit() {
            return Ok(None);
        }
        if self.proc_graph.authored
            && let Err(err) = self
                .workspace
                .interactive
                .paint
                .check_source_for_stroke_drag(&self.workspace.context.doc.db)
        {
            self.workspace.interactive.paint.clear_pending_commit();
            return Err(err);
        }
        let ver = self
            .workspace
            .interactive
            .paint
            .flush_if_dirty(&mut self.workspace.context.doc.db)?;
        if ver.is_some() {
            self.refresh_active_hero();
        }
        Ok(ver)
    }

    pub(crate) fn cancel_contact(&mut self) {
        if self.pointer.painting
            || self.pointer.pen.is_some()
            || self.workspace.interactive.paint.has_pending_commit()
        {
            self.release_pointer();
        }
    }

    fn release_pointer(&mut self) {
        self.pointer = PointerState::default();
        self.pen_active = false;
        self.pen_pressure = 1.0;
        if let Some(doc) = self.workspace.interactive.image_doc.as_mut()
            && doc.has_active_stroke()
        {
            let _ = doc.finish_interactive_stroke();
        }
        match self.flush_pending_paint() {
            Ok(Some(ver)) => {
                self.mode_status = format!("paint stroke -> v{ver}");
            }
            Ok(None) => {}
            Err(err) => {
                self.mode_status = format!("paint commit failed: {err}");
            }
        }
        self.end_sculpt_stroke();
        self.drag_entity_undo_pushed = false;
    }

    fn route_pointer(&mut self, ev: HostEvent) -> Result<(bool, Option<PenSample>), String> {
        if self.confirming_close() || ev == HostEvent::Close {
            if ev == HostEvent::Close {
                self.release_pointer();
            }
            return Ok((self.confirm_close_event(ev), None));
        }
        match ev {
            HostEvent::Pen(sample) => return self.route_pen(sample).map(|paint| (true, paint)),
            HostEvent::PointerCancel => {
                self.release_pointer();
                return Ok((true, None));
            }
            HostEvent::Click { .. }
            | HostEvent::ViewportPointerDown { .. }
            | HostEvent::ViewportPointerDrag { .. }
            | HostEvent::ViewportPointerUp
                if self.pointer.pen.is_some() =>
            {
                return Ok((true, None));
            }
            HostEvent::ViewportPointerDown { .. } | HostEvent::ViewportPointerUp => {
                self.release_pointer();
            }
            _ => {}
        }
        Ok((self.dispatch_host_event(ev)?, None))
    }

    fn route_pen(&mut self, sample: PenSample) -> Result<Option<PenSample>, String> {
        let previous = self.pointer.pen;
        if previous.is_some_and(|p| p.id != sample.id) {
            return Ok(None);
        }
        if matches!(sample.phase, PenPhase::Up | PenPhase::Cancel) {
            if previous.is_some() {
                self.release_pointer();
            }
            return Ok(None);
        }
        if !sample.valid() || previous.is_some_and(|p| p.t0_us > sample.t0_us) {
            self.release_pointer();
            return Err("invalid or out-of-order pen sample".into());
        }

        let (x, y) = (sample.x, sample.y);
        let ev = match (sample.phase, previous) {
            (PenPhase::Down, None) => {
                self.release_pointer();
                self.handle_click(x, y);
                HostEvent::ViewportPointerDown {
                    x,
                    y,
                    right_button: false,
                    shift: false,
                }
            }
            (PenPhase::Move, Some(last)) => HostEvent::ViewportPointerDrag {
                x,
                y,
                dx: x.saturating_sub(last.x),
                dy: y.saturating_sub(last.y),
                right_button: false,
                shift: false,
            },
            _ => return Ok(None), // No stroke from hover, duplicate down or stale motion.
        };
        self.pointer.pen = Some(sample);
        self.pen_active = true;
        self.pen_pressure = sample.pressure;
        self.dispatch_host_event(ev)?;
        Ok((self.pointer.painting
            && self.active_studio == StudioId::ImageTexture
            && self.mode_ui_frame().rect(IMG_CANVAS_RECT).contains(x, y))
        .then_some(sample))
    }
}
