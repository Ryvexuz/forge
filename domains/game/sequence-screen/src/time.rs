//! Frames and seconds: how times are written, read and snapped.

use studio_ui::controls::ruler::timecode;

use crate::film::within;

/// How times are shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shown {
    #[default]
    Timecode,
    Frames,
    Seconds,
}

impl Shown {
    pub fn next(self) -> Self {
        match self {
            Self::Timecode => Self::Frames,
            Self::Frames => Self::Seconds,
            Self::Seconds => Self::Timecode,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Timecode => "Time Code",
            Self::Frames => "Frames",
            Self::Seconds => "Seconds",
        }
    }
}

/// Times that are not further than this from a frame, in frames, are on it.
const NEAR: f64 = 2e-3;

/// The frames of a film.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clock {
    /// Frames per second.
    pub rate: f64,
    pub shown: Shown,
}

impl Clock {
    pub fn frame(&self, seconds: f64) -> f64 {
        seconds * self.rate
    }

    pub fn seconds(&self, frame: f64) -> f64 {
        frame / self.rate
    }

    /// Frames per second for time code, which counts whole ones.
    pub fn whole_rate(&self) -> u32 {
        self.rate.round().max(1.0) as u32
    }

    /// The nearest frame, in seconds.
    pub fn on_frame(&self, seconds: f64) -> f64 {
        self.seconds(self.frame(seconds).round())
    }

    /// As a file has it. A time that is on a frame is always written the same
    /// way, so that keys at the same frame are at the same time.
    pub fn tidy(&self, seconds: f64) -> f32 {
        let frame = self.frame(within(seconds));
        let near = frame.round();
        // Late in a long film a file cannot say it any better.
        let room = NEAR.max(near * 2e-7);
        let frame = if (frame - near).abs() <= room {
            near
        } else {
            frame
        };
        self.seconds(frame) as f32
    }

    pub fn text(&self, seconds: f64) -> String {
        let frame = self.frame(seconds);
        match self.shown {
            Shown::Timecode => timecode(frame.round() as i64, self.whole_rate()),
            Shown::Frames => {
                let near = (frame.round() - frame).abs() < 0.05;
                let decimals = usize::from(!near);
                format!("{frame:.decimals$}")
            }
            Shown::Seconds => format!("{seconds:.3} s"),
        }
    }

    /// Reads a time that somebody typed, in seconds: time code, `90` in what is
    /// shown, or with a unit `90f` or `1.5s`.
    pub fn read(&self, text: &str) -> Option<f64> {
        let text = text.trim();
        let number = |text: &str| -> Option<f64> {
            let number: f64 = text.trim().replace(',', ".").parse().ok()?;
            number.is_finite().then_some(number)
        };
        if let Some(seconds) = text.strip_suffix('s') {
            return number(seconds);
        }
        if let Some(frames) = text.strip_suffix('f') {
            return number(frames).map(|frame| self.seconds(frame));
        }
        if text.contains(':') {
            // Frames, seconds, minutes and hours, from the end.
            let parts: Option<Vec<f64>> = text.rsplit(':').map(number).collect();
            let parts = parts.filter(|parts| parts.len() <= 4)?;
            if parts.iter().any(|part| *part < 0.0) {
                return None;
            }
            let part = |at: usize| parts.get(at).copied().unwrap_or(0.0);
            let whole = part(1) + part(2) * 60.0 + part(3) * 3600.0;
            return Some(self.seconds(whole * f64::from(self.whole_rate()) + part(0)));
        }
        let number = number(text)?;
        Some(match self.shown {
            Shown::Seconds => number,
            Shown::Timecode | Shown::Frames => self.seconds(number),
        })
    }
}

/// What times jump to when something is dragged near them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snap {
    pub on: bool,
    pub frames: bool,
    /// Keys, and the beginnings and ends of items.
    pub things: bool,
    pub playhead: bool,
}

impl Default for Snap {
    fn default() -> Self {
        Self {
            on: true,
            frames: true,
            things: true,
            playhead: true,
        }
    }
}

/// Changes how far something is moved so that one of its `anchors` meets one of
/// the `targets`, which rise, if that is not further than `reach` away. Also
/// says where that is.
pub fn meet(anchors: &[f64], targets: &[f64], by: f64, reach: f64) -> Option<(f64, f64)> {
    let mut best: Option<(f64, f64)> = None;
    for anchor in anchors {
        let to = anchor + by;
        let next = targets.partition_point(|target| *target < to);
        let near = [next.checked_sub(1), Some(next)];
        for &target in near.into_iter().flatten().filter_map(|at| targets.get(at)) {
            let off = target - to;
            if off.abs() <= reach && best.is_none_or(|(found, _)| off.abs() < (found - by).abs()) {
                best = Some((target - anchor, target));
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn clock(rate: f64, shown: Shown) -> Clock {
        Clock { rate, shown }
    }

    #[test]
    fn times_are_read_the_way_they_are_written() {
        for rate in [23.976, 25.0, 29.97, 60.0] {
            for shown in [Shown::Timecode, Shown::Frames] {
                let clock = clock(rate, shown);
                for frame in [0, 1, 59, 60, 1000, 123_456] {
                    let seconds = clock.seconds(f64::from(frame));
                    let text = clock.text(seconds);
                    let back = clock.read(&text).unwrap();
                    assert!((back - seconds).abs() < 1e-6, "{rate} {text}: {back}");
                }
            }
        }
        let c = clock(25.0, Shown::Seconds);
        assert_eq!(c.text(1.5), "1.500 s");
        assert_eq!(c.read("1,5"), Some(1.5));
        assert_eq!((c.read("50f"), c.read("2:12")), (Some(2.0), Some(2.48)));
        assert_eq!(
            (c.read("soon"), c.read("1:-2"), c.read("inf")),
            (None, None, None)
        );
        assert_eq!(clock(25.0, Shown::Frames).text(0.5), "12.5");
    }

    #[test]
    fn a_frame_is_one_time_however_it_was_reached() {
        for rate in [23.976, 24.0, 30.0, 59.94] {
            let clock = clock(rate, Shown::Frames);
            let step = 1.0 / rate;
            let mut time = 0.0;
            for frame in 0..100_000_u32 {
                let there = clock.tidy(clock.seconds(f64::from(frame)));
                assert_eq!(clock.tidy(time), there, "{rate}: {frame}");
                // Through a file and back.
                assert_eq!(clock.tidy(f64::from(there)), there, "{rate}: {frame}");
                time += step;
            }
            // What lies between frames stays there.
            assert!((f64::from(clock.tidy(step * 1.5)) - step * 1.5).abs() < 1e-6);
        }
    }

    #[test]
    fn the_nearest_anchor_meets_the_nearest_target() {
        let targets = [0.0, 1.0, 4.0];
        assert_eq!(meet(&[0.5, 2.0], &targets, 1.95, 0.1), Some((2.0, 4.0)));
        assert_eq!(meet(&[0.5, 2.0], &targets, 1.8, 0.1), None);
        assert_eq!(meet(&[0.5, 2.0], &targets, 0.46, 0.1), Some((0.5, 1.0)));
        assert_eq!(meet(&[], &targets, 1.0, 1.0), None);
    }
}
