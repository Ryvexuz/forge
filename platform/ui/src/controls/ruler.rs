//! A time ruler with a playhead.
//!
//! Time is counted in frames. A [`TimeView`] says which part shows; give the
//! same one to a [curve editor](super::curve) or to tracks below the ruler and
//! they stay in step.
//!
//! Drag on the ruler to move the playhead. The wheel scrolls, with Ctrl it
//! zooms around the pointer. On the keyboard, Left and Right step one frame,
//! Page Up and Page Down one second, Home and End go to the ends, and `+` and
//! `-` zoom.

use egui::accesskit::{Action, Role};
use egui::{Key, Modifiers, Rect, Sense, Stroke, Ui, WidgetInfo, pos2, vec2};

use super::{Edit, Outcome, focus_ring, keep_keys, load, store, take_key};
use crate::theme::{Palette, small};

/// Which part of time shows, and how large.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TimeView {
    /// The time at the left edge, in frames.
    pub start: f64,
    /// Points per frame.
    pub zoom: f64,
}

impl Default for TimeView {
    fn default() -> Self {
        Self {
            start: 0.0,
            zoom: 4.0,
        }
    }
}

impl TimeView {
    const CLOSEST: f64 = 200.0;
    const FARTHEST: f64 = 1e-4;

    pub fn x_of(&self, area: Rect, time: f64) -> f32 {
        area.left() + ((time - self.start) * self.zoom) as f32
    }

    pub fn time_at(&self, area: Rect, x: f32) -> f64 {
        self.start + f64::from(x - area.left()) / self.zoom
    }

    /// Zooms and keeps the time at `x` where it is.
    pub fn zoom_around(&mut self, area: Rect, x: f32, factor: f64) {
        let time = self.time_at(area, x);
        self.zoom = (self.zoom * factor).clamp(Self::FARTHEST, Self::CLOSEST);
        self.start = time - f64::from(x - area.left()) / self.zoom;
    }

    /// Shows a stretch of time from edge to edge.
    pub fn fit(&mut self, area: Rect, from: f64, to: f64) {
        let length = (to - from).max(1.0);
        self.zoom =
            (f64::from(area.width()) / (length * 1.05)).clamp(Self::FARTHEST, Self::CLOSEST);
        self.start = from - length * 0.025;
    }

    /// Scrolls just far enough to show this time.
    pub fn reveal(&mut self, area: Rect, time: f64) {
        let width = f64::from(area.width()) / self.zoom;
        let margin = (12.0 / self.zoom).min(width / 4.0);
        if time < self.start + margin {
            self.start = time - margin;
        } else if time > self.start + width - margin {
            self.start = time - width + margin;
        }
    }

    /// Takes wheel and pinch movement while the pointer is over `area`.
    pub fn follow_wheel(&mut self, ui: &Ui, area: Rect) {
        if !ui.rect_contains_pointer(area) {
            return;
        }
        let Some(pointer) = ui.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        let zoom = ui.input(egui::InputState::zoom_delta);
        if zoom != 1.0 {
            self.zoom_around(area, pointer.x, f64::from(zoom));
            return;
        }
        ui.input_mut(|input| {
            let moved = input.smooth_scroll_delta.x + input.smooth_scroll_delta.y;
            self.start -= f64::from(moved) / self.zoom;
            input.smooth_scroll_delta = egui::Vec2::ZERO;
        });
    }

    /// Frames between two labelled lines, and how many parts lie between them.
    pub fn steps(&self, rate: u32, label_width: f32) -> (i64, i64) {
        let rate = i64::from(rate.max(1));
        let frames = [(1, 1), (2, 2), (5, 5), (10, 10)];
        let seconds = [
            (1, 4),
            (2, 4),
            (5, 5),
            (10, 5),
            (15, 3),
            (30, 6),
            (60, 6),
            (120, 4),
            (300, 5),
            (600, 5),
            (1800, 6),
            (3600, 6),
            (7200, 4),
            (18000, 5),
            (36000, 5),
            (86400, 6),
        ];
        let wide = f64::from(label_width) / self.zoom;
        frames
            .into_iter()
            .filter(|&(step, _)| step < rate && rate % step == 0)
            .chain(seconds.map(|(step, parts)| (step * rate, parts)))
            .map(|(step, parts)| (step, if step % parts == 0 { parts } else { 1 }))
            .find(|&(step, _)| step as f64 >= wide)
            .unwrap_or((864_000 * rate, 10))
    }
}

/// `01:02:03:04` for hours, minutes, seconds and frames. Counts every frame;
/// for 29.97 pictures a second give 30.
pub fn timecode(frame: i64, rate: u32) -> String {
    let rate = i64::from(rate.max(1));
    let sign = if frame < 0 { "-" } else { "" };
    let frame = frame.abs();
    let seconds = frame / rate;
    format!(
        "{sign}{:02}:{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        frame % rate
    )
}

/// Shows the ruler and moves the playhead.
#[must_use = "show it with .show(ui, view, playhead)"]
pub struct Ruler<'a> {
    name: &'a str,
    rate: u32,
    range: (i64, i64),
    label: Option<&'a dyn Fn(i64) -> String>,
}

pub const RULER_HEIGHT: f32 = 26.0;

impl<'a> Ruler<'a> {
    /// `rate` is in frames per second; `range` is the first and the last frame.
    pub fn new(name: &'a str, rate: u32, range: (i64, i64)) -> Self {
        Self {
            name,
            rate,
            range,
            label: None,
        }
    }

    /// Writes times another way than as time code, such as drop-frame or plain
    /// frame numbers.
    pub fn label(mut self, label: &'a dyn Fn(i64) -> String) -> Self {
        self.label = Some(label);
        self
    }

    pub fn show(self, ui: &mut Ui, view: &mut TimeView, playhead: &mut i64) -> Outcome {
        let id = ui.make_persistent_id(self.name);
        let (_, rect) = ui.allocate_space(vec2(ui.available_width(), RULER_HEIGHT));
        let (first, last) = self.range;
        let mut edit = Edit::NONE;
        let before = *playhead;

        let focused = ui.memory(|memory| memory.has_focus(id));
        if focused && ui.is_enabled() {
            let ctx = ui.ctx();
            let count = |key| take_key(ctx, Modifiers::NONE, key) as i64;
            let second = i64::from(self.rate);
            *playhead += count(Key::ArrowRight) - count(Key::ArrowLeft);
            *playhead += (count(Key::PageDown) - count(Key::PageUp)) * second;
            if count(Key::Home) > 0 {
                *playhead = first;
            }
            if count(Key::End) > 0 {
                *playhead = last;
            }
            let zoom = count(Key::Plus) + count(Key::Equals) - count(Key::Minus);
            if zoom != 0 {
                let x = view
                    .x_of(rect, *playhead as f64)
                    .clamp(rect.left(), rect.right());
                view.zoom_around(rect, x, 1.25_f64.powi(zoom as i32));
            }
        }
        for (action, step) in [(Action::Increment, 1), (Action::Decrement, -1)] {
            let count = ui.input(|input| input.num_accesskit_action_requests(id, action));
            *playhead += count as i64 * step;
        }
        *playhead = (*playhead).clamp(first, last);
        if *playhead != before {
            edit = Edit::INSTANT;
            view.reveal(rect, *playhead as f64);
        }

        let response = ui.interact(rect, id, Sense::click_and_drag());
        if focused {
            keep_keys(ui, id, true, true, false);
        }
        view.follow_wheel(ui, rect);

        let mut dragging: bool = load(ui, id);
        if response.is_pointer_button_down_on()
            && ui.input(|input| input.pointer.primary_down())
            && let Some(pointer) = response.interact_pointer_pos()
        {
            response.request_focus();
            let frame = view.time_at(rect, pointer.x).round();
            let frame = (frame.clamp(first as f64, last as f64)) as i64;
            if !dragging {
                edit.began = true;
                dragging = true;
            }
            if frame != *playhead {
                *playhead = frame;
                edit.live = true;
            }
            view.reveal(rect, *playhead as f64);
        } else if dragging {
            dragging = false;
            edit.committed = true;
        }
        store(ui, id, dragging);

        let text = |frame: i64| match self.label {
            Some(label) => label(frame),
            None => timecode(frame, self.rate),
        };
        let enabled = ui.is_enabled();
        response.widget_info(|| WidgetInfo::slider(enabled, *playhead as f64, self.name));
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_role(Role::Slider);
            node.set_value(text(*playhead));
            node.set_min_numeric_value(first as f64);
            node.set_max_numeric_value(last as f64);
            node.set_numeric_value_step(1.0);
            node.add_action(Action::Increment);
            node.add_action(Action::Decrement);
        });

        if ui.is_rect_visible(rect) {
            let p = Palette::of(ui);
            let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
            painter.rect_filled(rect, 0.0, p.bar);
            let sample = painter.layout_no_wrap(text(last), small(), p.text_weak);
            let (step, parts) = view.steps(self.rate, sample.size().x + 16.0);
            let small_step = step / parts;
            let from = (view.start / small_step as f64).floor() as i64;
            let to = (view.time_at(rect, rect.right()) / small_step as f64).ceil() as i64;
            for tick in from..=to {
                let frame = tick * small_step;
                let x = painter.round_to_pixel_center(view.x_of(rect, frame as f64));
                let main = tick.rem_euclid(parts) == 0;
                let height = if main { 10.0 } else { 5.0 };
                let inside = (first..=last).contains(&frame);
                let color = if main && inside {
                    p.text_weak
                } else {
                    p.control_border
                        .gamma_multiply(if inside { 0.8 } else { 0.4 })
                };
                painter.vline(
                    x,
                    rect.bottom() - height..=rect.bottom(),
                    Stroke::new(1.0, color),
                );
                if main && inside {
                    let galley = painter.layout_no_wrap(text(frame), small(), p.text_weak);
                    super::text_at(&painter, x + 4.0, rect.top() + 8.0, galley);
                }
            }
            let line = painter.round_to_pixel_center(rect.bottom() - 0.5);
            painter.hline(rect.x_range(), line, Stroke::new(1.0, p.border));
            paint_playhead(ui, &painter, rect, view, *playhead, true);
            if focused {
                focus_ring(ui, rect);
            }
        }
        Outcome { response, edit }
    }
}

/// Draws the playhead over an area below the ruler, or with its handle in the
/// ruler itself.
pub(crate) fn paint_playhead(
    ui: &Ui,
    painter: &egui::Painter,
    area: Rect,
    view: &TimeView,
    frame: i64,
    handle: bool,
) {
    let p = Palette::of(ui);
    let x = painter.round_to_pixel_center(view.x_of(area, frame as f64));
    let top = if handle {
        area.top() + 16.0
    } else {
        area.top()
    };
    painter.vline(x, top..=area.bottom(), Stroke::new(1.0, p.accent));
    if handle {
        painter.add(egui::Shape::convex_polygon(
            vec![
                pos2(x - 5.0, area.top() + 15.0),
                pos2(x + 5.0, area.top() + 15.0),
                pos2(x + 5.0, area.top() + 19.0),
                pos2(x, area.top() + 24.0),
                pos2(x - 5.0, area.top() + 19.0),
            ],
            p.accent,
            Stroke::NONE,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_code_counts_frames() {
        assert_eq!(timecode(0, 24), "00:00:00:00");
        assert_eq!(timecode(24 * 3661 + 5, 24), "01:01:01:05");
        assert_eq!(timecode(-1, 25), "-00:00:00:01");
    }

    #[test]
    fn labels_never_crowd_and_ticks_are_whole_frames() {
        let mut view = TimeView::default();
        for rate in [24, 25, 30, 60, 1] {
            let mut zoom = TimeView::FARTHEST;
            while zoom < TimeView::CLOSEST {
                view.zoom = zoom;
                let (step, parts) = view.steps(rate, 80.0);
                assert!(step as f64 * zoom >= 80.0, "{rate} fps at {zoom}: {step}");
                assert_eq!(step % parts, 0);
                zoom *= 1.3;
            }
        }
    }

    #[test]
    fn zooming_keeps_the_time_under_the_pointer() {
        let area = Rect::from_min_size(pos2(10.0, 0.0), vec2(500.0, 20.0));
        let mut view = TimeView {
            start: 100.0,
            zoom: 3.0,
        };
        let time = view.time_at(area, 260.0);
        view.zoom_around(area, 260.0, 1.7);
        assert!((view.time_at(area, 260.0) - time).abs() < 1e-9);
    }
}
