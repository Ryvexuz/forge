//! SMPTE timecode with exact drop-frame (29.97 / 59.94) frame-count conversion.

use std::error::Error;
use std::fmt;

/// Standard SMPTE / broadcast frame rates supported by [`Timecode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameRate {
    /// 24 fps integer (non-drop).
    Fps24,
    /// 25 fps integer (PAL, non-drop).
    Fps25,
    /// 30 fps integer (non-drop).
    Fps30,
    /// 29.97 fps (`30000/1001`) drop-frame (drops frames 0..=1 on non-10th minutes).
    Fps2997Df,
    /// 29.97 fps (`30000/1001`) non-drop-frame.
    Fps2997Ndf,
    /// 50 fps integer (non-drop).
    Fps50,
    /// 60 fps integer (non-drop).
    Fps60,
    /// 59.94 fps (`60000/1001`) drop-frame (drops frames 0..=3 on non-10th minutes).
    Fps5994Df,
    /// 59.94 fps (`60000/1001`) non-drop-frame.
    Fps5994Ndf,
    /// 23.976 fps (`24000/1001`) non-drop-frame.
    Fps23976,
}

impl FrameRate {
    /// Returns the nominal integer frames per second used for the frames field.
    pub const fn nominal(self) -> u8 {
        match self {
            Self::Fps24 | Self::Fps23976 => 24,
            Self::Fps25 => 25,
            Self::Fps30 | Self::Fps2997Df | Self::Fps2997Ndf => 30,
            Self::Fps50 => 50,
            Self::Fps60 | Self::Fps5994Df | Self::Fps5994Ndf => 60,
        }
    }

    /// Returns `true` if this rate uses SMPTE drop-frame numbering.
    pub const fn is_drop(self) -> bool {
        matches!(self, Self::Fps2997Df | Self::Fps5994Df)
    }

    /// Returns the exact rational frame rate `(numerator, denominator)` in frames per second.
    pub const fn rational(self) -> (u32, u32) {
        match self {
            Self::Fps24 => (24, 1),
            Self::Fps25 => (25, 1),
            Self::Fps30 => (30, 1),
            Self::Fps2997Df | Self::Fps2997Ndf => (30_000, 1_001),
            Self::Fps50 => (50, 1),
            Self::Fps60 => (60, 1),
            Self::Fps5994Df | Self::Fps5994Ndf => (60_000, 1_001),
            Self::Fps23976 => (24_000, 1_001),
        }
    }

    /// Number of frame numbers dropped at the start of every minute not divisible by 10.
    const fn drop_count(self) -> u8 {
        match self {
            Self::Fps2997Df => 2,
            Self::Fps5994Df => 4,
            _ => 0,
        }
    }

    /// Total number of representable frames in a 24-hour SMPTE timecode cycle.
    pub const fn frames_per_day(self) -> u64 {
        let nominal = self.nominal() as u64;
        let drops = self.drop_count() as u64;
        // 24h = 86_400 nominal seconds; 24 * 54 = 1_296 non-10th minutes per day.
        86_400 * nominal - 1_296 * drops
    }
}

/// Errors produced when constructing, parsing, or performing arithmetic on [`Timecode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimecodeError {
    /// One or more timecode fields (`hours`, `minutes`, `seconds`, `frames`) are out of range.
    FieldOutOfRange,
    /// The frame label is skipped by drop-frame rules (e.g. `00:01:00;00` at 29.97 DF).
    DroppedFrameNumber,
    /// Input string does not conform to `HH:MM:SS:FF` or `HH:MM:SS;FF`.
    ParseError(String),
    /// The `;` drop-frame separator was used with a non-drop-frame [`FrameRate`].
    SeparatorMismatch,
    /// Frame count exceeds the 24-hour timecode range (`00:00:00:00` .. `23:59:59:FF`).
    Overflow,
    /// Frame arithmetic produced a negative frame count.
    NegativeFrames,
}

impl fmt::Display for TimecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FieldOutOfRange => write!(f, "timecode field out of range"),
            Self::DroppedFrameNumber => write!(f, "dropped frame number in drop-frame timecode"),
            Self::ParseError(msg) => write!(f, "timecode parse error: {msg}"),
            Self::SeparatorMismatch => {
                write!(f, "drop-frame separator ';' is not valid for non-drop rate")
            }
            Self::Overflow => write!(f, "timecode exceeds 24-hour range"),
            Self::NegativeFrames => {
                write!(f, "timecode frame arithmetic resulted in negative frames")
            }
        }
    }
}

impl Error for TimecodeError {}

/// A validated 24-hour SMPTE timecode label associated with a [`FrameRate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Timecode {
    /// Hours in `0..24`.
    pub hours: u8,
    /// Minutes in `0..60`.
    pub minutes: u8,
    /// Seconds in `0..60`.
    pub seconds: u8,
    /// Frames in `0..rate.nominal()` (excluding dropped labels for drop-frame rates).
    pub frames: u8,
    /// Associated SMPTE frame rate.
    pub rate: FrameRate,
}

impl Timecode {
    /// Constructs and validates a SMPTE timecode.
    ///
    /// Rejects out-of-range fields with [`TimecodeError::FieldOutOfRange`] and
    /// skipped drop-frame labels (frames `0..2` at 29.97 DF or `0..4` at 59.94 DF
    /// at second 0 of every minute not divisible by 10) with
    /// [`TimecodeError::DroppedFrameNumber`].
    pub fn new(
        hours: u8,
        minutes: u8,
        seconds: u8,
        frames: u8,
        rate: FrameRate,
    ) -> Result<Self, TimecodeError> {
        if hours >= 24 || minutes >= 60 || seconds >= 60 || frames >= rate.nominal() {
            return Err(TimecodeError::FieldOutOfRange);
        }
        let drops = rate.drop_count();
        if drops > 0 && seconds == 0 && !minutes.is_multiple_of(10) && frames < drops {
            return Err(TimecodeError::DroppedFrameNumber);
        }
        Ok(Self {
            hours,
            minutes,
            seconds,
            frames,
            rate,
        })
    }

    /// Converts this timecode into its zero-based frame count from `00:00:00:00`.
    pub const fn to_frames(self) -> u64 {
        let total_minutes = (self.hours as u64) * 60 + (self.minutes as u64);
        let total_seconds = total_minutes * 60 + (self.seconds as u64);
        let nominal_frames = total_seconds * (self.rate.nominal() as u64) + (self.frames as u64);
        let drops = self.rate.drop_count() as u64;
        if drops == 0 {
            nominal_frames
        } else {
            let dropped_minutes = total_minutes - total_minutes / 10;
            nominal_frames.saturating_sub(dropped_minutes * drops)
        }
    }

    /// Converts a zero-based frame count into a [`Timecode`] at `rate`.
    ///
    /// Returns [`TimecodeError::Overflow`] if `n` reaches or exceeds 24 hours
    /// (never wraps silently).
    pub fn from_frames(n: u64, rate: FrameRate) -> Result<Self, TimecodeError> {
        if n >= rate.frames_per_day() {
            return Err(TimecodeError::Overflow);
        }
        let nominal = rate.nominal() as u64;
        let drops = rate.drop_count() as u64;
        let adjusted = if drops == 0 {
            n
        } else {
            let frames_per_10_min = 600 * nominal - 9 * drops;
            let frames_per_dropped_min = 60 * nominal - drops;
            let ten_min_blocks = n / frames_per_10_min;
            let rem = n % frames_per_10_min;
            let extra_dropped_minutes = if rem < drops {
                0
            } else {
                (rem - drops) / frames_per_dropped_min
            };
            let total_dropped = (9 * ten_min_blocks + extra_dropped_minutes) * drops;
            n + total_dropped
        };

        let frames = (adjusted % nominal) as u8;
        let total_seconds = adjusted / nominal;
        let seconds = (total_seconds % 60) as u8;
        let total_minutes = total_seconds / 60;
        let minutes = (total_minutes % 60) as u8;
        let hours = (total_minutes / 60) as u8;

        Ok(Self {
            hours,
            minutes,
            seconds,
            frames,
            rate,
        })
    }

    /// Parses a timecode string formatted as `HH:MM:SS:FF` or `HH:MM:SS;FF`.
    ///
    /// The `;` separator before the frames field is accepted only for drop-frame rates;
    /// using `;` with a non-drop-frame rate returns [`TimecodeError::SeparatorMismatch`].
    pub fn parse(s: &str, rate: FrameRate) -> Result<Self, TimecodeError> {
        let bytes = s.as_bytes();
        if bytes.len() != 11 {
            return Err(TimecodeError::ParseError(format!(
                "expected 11-character timecode HH:MM:SS:FF or HH:MM:SS;FF, got {} bytes",
                bytes.len()
            )));
        }
        if bytes[2] != b':' || bytes[5] != b':' {
            return Err(TimecodeError::ParseError(
                "expected ':' separators between hours, minutes, and seconds".to_string(),
            ));
        }
        let is_semicolon = match bytes[8] {
            b':' => false,
            b';' => true,
            _ => {
                return Err(TimecodeError::ParseError(
                    "expected ':' or ';' before frames field".to_string(),
                ));
            }
        };

        let hours = parse_two_digits(bytes[0], bytes[1], "hours")?;
        let minutes = parse_two_digits(bytes[3], bytes[4], "minutes")?;
        let seconds = parse_two_digits(bytes[6], bytes[7], "seconds")?;
        let frames = parse_two_digits(bytes[9], bytes[10], "frames")?;

        if is_semicolon && !rate.is_drop() {
            return Err(TimecodeError::SeparatorMismatch);
        }

        Self::new(hours, minutes, seconds, frames, rate)
    }

    /// Adds a signed frame delta to this timecode without wrapping.
    ///
    /// Returns [`TimecodeError::NegativeFrames`] if the result would be below zero,
    /// or [`TimecodeError::Overflow`] if it would reach or exceed 24 hours.
    pub fn add_frames(self, delta: i64) -> Result<Self, TimecodeError> {
        // Validate fields in case `self` was constructed directly via struct literal.
        Self::new(
            self.hours,
            self.minutes,
            self.seconds,
            self.frames,
            self.rate,
        )?;
        let target = (self.to_frames() as i128) + (delta as i128);
        if target < 0 {
            return Err(TimecodeError::NegativeFrames);
        }
        let limit = self.rate.frames_per_day() as i128;
        if target >= limit {
            return Err(TimecodeError::Overflow);
        }
        Self::from_frames(target as u64, self.rate)
    }

    /// Returns the exact elapsed time in seconds as a reduced rational `(num, den)`.
    pub const fn to_seconds_rational(self) -> (u64, u64) {
        let frames = self.to_frames() as u128;
        let (rate_num, rate_den) = self.rate.rational();
        let num = frames * (rate_den as u128);
        let den = rate_num as u128;
        let g = gcd_u128(num, den);
        ((num / g) as u64, (den / g) as u64)
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sep = if self.rate.is_drop() { ';' } else { ':' };
        write!(
            f,
            "{:02}:{:02}:{:02}{}{:02}",
            self.hours, self.minutes, self.seconds, sep, self.frames
        )
    }
}

fn parse_two_digits(hi: u8, lo: u8, field: &str) -> Result<u8, TimecodeError> {
    if !hi.is_ascii_digit() || !lo.is_ascii_digit() {
        return Err(TimecodeError::ParseError(format!(
            "invalid digits in {field} field"
        )));
    }
    Ok((hi - b'0') * 10 + (lo - b'0'))
}

const fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}
