//! One pointer owns a gesture. Live and replayed samples use the same Studio dispatch.
use crate::DesktopStudioApp;
use crate::modes_ui::IMG_CANVAS_RECT;
use crate::studio_shell::StudioId;
use crate::win32_host::HostEvent;
use window_input::latency::Clock;
use window_input::pen::{PenPhase, PenSample};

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

    pub fn handle_event(&mut self, ev: HostEvent) -> Result<bool, String> {
        self.route_pointer(ev).map(|(keep_running, _)| keep_running)
    }

    pub(crate) fn cancel_contact(&mut self) {
        if self.pointer.painting || self.pointer.pen.is_some() {
            self.release_pointer();
        }
    }

    fn release_pointer(&mut self) {
        self.pointer = PointerState::default();
        self.pen_active = false;
        self.pen_pressure = 1.0;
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
            && IMG_CANVAS_RECT.contains(x, y))
        .then_some(sample))
    }
}
