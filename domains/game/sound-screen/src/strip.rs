//! Time from left to right: which part of it shows, and pictures of sounds.

use studio_ui::egui::Painter;
use studio_ui::{Color32, Edit, Key, Rect, Response, Stroke, Ui, pos2, vec2};

use crate::library::Sound;

/// The part of a sound or a piece of music that shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strip {
    /// Seconds at the left edge.
    start: f64,
    /// How many times larger than all of it.
    zoom: f64,
}

impl Default for Strip {
    fn default() -> Self {
        Self {
            start: 0.0,
            zoom: 1.0,
        }
    }
}

/// Seconds to points and back, for one area.
#[derive(Clone, Copy)]
pub struct Scale {
    pub area: Rect,
    start: f64,
    /// Points for a second.
    pub second: f64,
}

impl Scale {
    /// The same time from left to right in another area below or above.
    pub fn within(self, area: Rect) -> Self {
        Self { area, ..self }
    }

    pub fn x(&self, seconds: f64) -> f32 {
        self.area.left() + ((seconds - self.start) * self.second) as f32
    }

    pub fn time(&self, x: f32) -> f64 {
        self.start + f64::from(x - self.area.left()) / self.second
    }

    /// Seconds at the left and right edge.
    pub fn shows(&self) -> [f64; 2] {
        [self.start, self.time(self.area.right())]
    }
}

impl Strip {
    /// Follows the wheel and the middle button over `response`. `length` is
    /// how many seconds there are in all.
    pub fn update(&mut self, ui: &Ui, response: &Response, area: Rect, length: f64) -> Scale {
        let length = length.max(1e-3);
        let width = f64::from(area.width()).max(1.0);
        if response.contains_pointer() {
            let (scroll, at) = ui.input_mut(|input| {
                let scroll = std::mem::take(&mut input.smooth_scroll_delta);
                (scroll, input.pointer.hover_pos())
            });
            if scroll.y != 0.0
                && let Some(at) = at
            {
                let share = f64::from(at.x - area.left()) / width;
                let before = self.start + share * length / self.zoom;
                let zoom = self.zoom * (f64::from(scroll.y) / 200.0).exp();
                self.zoom = zoom.clamp(1.0, (length * 200.0).max(1.0));
                self.start = before - share * length / self.zoom;
            }
            self.start -= f64::from(scroll.x) / width * length / self.zoom;
        }
        if response.dragged_by(studio_ui::PointerButton::Middle) {
            self.start -= f64::from(response.drag_delta().x) / width * length / self.zoom;
        }
        let shown = length / self.zoom;
        self.start = self.start.clamp(0.0, length - shown);
        Scale {
            area,
            start: self.start,
            second: width / shown,
        }
    }
}

/// Draws a sound that begins at `from` seconds, up to `until`.
pub fn wave(painter: &Painter, scale: Scale, sound: &Sound, [from, until]: [f64; 2], ink: Color32) {
    let area = scale.area;
    let data = &sound.data;
    let (frames, rate) = (data.frames(), f64::from(data.sample_rate()));
    let end = (from + frames as f64 / rate).min(until);
    let left = scale.x(from).max(area.left());
    let right = scale.x(end).min(area.right());
    if frames == 0 || right <= left {
        return;
    }
    let channels = usize::from(data.channels()).max(1);
    let per_piece = frames.div_ceil(sound.peaks.len()).max(1);
    let half = area.height() / 2.0 - 2.0;
    let stroke = Stroke::new(1.0, ink);
    let frame = |x: f32| (((scale.time(x) - from) * rate).max(0.0) as usize).min(frames - 1);
    let mut x = left.floor() + 0.5;
    while x < right {
        let (first, last) = (frame(x), frame(x + 1.0));
        let pieces: &mut dyn Iterator<Item = [f32; 2]> = if last - first >= per_piece {
            let last = (last / per_piece).min(sound.peaks.len() - 1);
            &mut sound.peaks[first / per_piece..=last].iter().copied()
        } else {
            let samples = &data.samples()[first * channels..(last + 1) * channels];
            &mut samples.iter().map(|&sample| [sample, sample])
        };
        let (low, high) = pieces.fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), p| {
            (low.min(p[0]), high.max(p[1]))
        });
        let y = |value: f32| area.center().y - value.clamp(-1.0, 1.0) * half;
        let (top, bottom) = (y(high), y(low));
        // Silence is a line.
        let bottom = bottom.max(top + 1.0);
        painter.line_segment([pos2(x, top), pos2(x, bottom)], stroke);
        x += 1.0;
    }
}

/// A line from top to bottom, if that time shows.
pub fn upright(painter: &Painter, scale: Scale, seconds: f64, stroke: Stroke) {
    let x = scale.x(seconds);
    let area = scale.area;
    if x >= area.left() - 1.0 && x <= area.right() + 1.0 {
        painter.line_segment([pos2(x, area.top()), pos2(x, area.bottom())], stroke);
    }
}

/// What a drag does to a value. Escape gives it up.
pub fn dragged(ui: &Ui, response: &Response) -> Edit {
    let escape = ui.input(|input| input.key_pressed(Key::Escape));
    if response.dragged() && escape {
        ui.ctx().stop_dragging();
        return Edit {
            cancelled: true,
            ..Edit::NONE
        };
    }
    Edit {
        began: response.drag_started(),
        live: response.dragged(),
        committed: response.drag_stopped(),
        cancelled: false,
    }
}

/// The place where a line can be taken hold of.
pub fn grip(scale: Scale, seconds: f64) -> Rect {
    let at = pos2(scale.x(seconds), scale.area.center().y);
    Rect::from_center_size(at, vec2(9.0, scale.area.height()))
}
