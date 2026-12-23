//! Capture text once per native pump. Route each event through the live modal
//! state, including prompts opened earlier in that same batch.
use super::{DesktopStudioApp, HostEvent, Win32Window, recovery_after_event};
use crate::{pen_input::PaintedSample, session::recovery::Recovery};
use window_input::latency::Clock;

pub(super) struct FrameInput {
    /// Count the native batch even if a close request ends dispatch early.
    pub(super) received: u64,
    pub(super) painted: Vec<PaintedSample>,
    pub(super) keep_running: bool,
}

fn capture_text(app: &DesktopStudioApp) -> bool {
    app.confirming_close()
        || app.project_prompt_active()
        || app.is_dev_text_editing()
        || app.showing_notebook()
}

impl FrameInput {
    fn new(count: usize) -> Self {
        Self {
            received: count as u64,
            painted: Vec::new(),
            keep_running: true,
        }
    }

    fn dispatch(&mut self, app: &mut DesktopStudioApp, event: HostEvent, clock: &impl Clock) {
        let (keep_running, dab) = app.handle_window_event(event, clock);
        self.keep_running = keep_running;
        if let Some(dab) = dab {
            self.painted.push(dab);
        }
    }
}

pub(super) fn pump(
    app: &mut DesktopStudioApp,
    window: &mut Win32Window,
    recovery: &mut Option<Recovery>,
) -> FrameInput {
    window.set_text_capture(capture_text(app));
    let events = app.trail_events(window);
    let mut input = FrameInput::new(events.len());
    for event in events {
        input.dispatch(app, event, window.clock());
        if event == HostEvent::Close && input.keep_running {
            window.cancel_close();
        }
        // A later event in this pump may close a newly installed project.
        if let Err(message) = recovery_after_event(app, recovery, input.keep_running) {
            app.show_ui_error("Recovery failed", &message);
        }
        if !input.keep_running {
            break;
        }
    }
    input
}

#[cfg(test)]
mod tests {
    use super::{DesktopStudioApp, FrameInput, HostEvent as E, capture_text};
    use crate::studio_shell::StudioId;
    use window_input::{
        latency::FakeClock,
        pen::{PenPhase, PenSample, PenTimeSource},
    };

    #[test]
    fn prompts_own_queued_events_and_a_cancelled_stroke_does_not_resume() {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::ImageTexture);
        app.mark_startup_baseline();
        let clock = FakeClock::new(200);
        let tip = PenSample {
            id: 13,
            phase: PenPhase::Down,
            x: 33,
            y: 145,
            pressure: 0.5,
            tilt_x: -30,
            tilt_y: 46,
            rotation: 0,
            t0_us: 100,
            source: PenTimeSource::Synthetic,
        };
        let mut input = FrameInput::new(7);
        assert!(!capture_text(&app));
        input.dispatch(&mut app, E::SaveProjectAs, &clock);
        assert!(capture_text(&app));
        input.dispatch(&mut app, E::Pen(tip), &clock);
        assert!(input.painted.is_empty());
        input.dispatch(&mut app, E::TextEscape, &clock);
        assert!(!capture_text(&app));
        input.dispatch(&mut app, E::Pen(tip), &clock);
        input.dispatch(&mut app, E::PointerCancel, &clock);
        input.dispatch(
            &mut app,
            E::Pen(PenSample {
                phase: PenPhase::Move,
                x: 95,
                t0_us: 120,
                ..tip
            }),
            &clock,
        );
        assert_eq!(input.painted.len(), 1);
        assert_eq!(input.painted[0].sample, tip);
        assert_eq!(input.painted[0].painted_us, 200);
        input.dispatch(&mut app, E::Close, &clock);
        assert!(input.keep_running && capture_text(&app) && app.confirming_close());
        app.step_and_render().unwrap();
        let mut next = FrameInput::new(2);
        next.dispatch(&mut app, E::SelectStudio(StudioId::Cad), &clock);
        assert_eq!(app.active_studio, StudioId::ImageTexture);
        next.dispatch(&mut app, E::TextEscape, &clock);
        assert!(next.keep_running && !capture_text(&app) && app.project_is_dirty());
    }
}
