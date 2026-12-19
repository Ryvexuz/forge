//! SMPTE RP 12M non-drop-frame and drop-frame timecode conversion and parsing.

use std::fmt;

const DF_2997_PER_10MIN: u64 = 17_982;
const DF_2997_PER_MIN: u64 = 1_798;
const DF_2997_DROP_PER_10MIN: u64 = 18;
const DF_2997_MAX_24H_FRAMES: u64 = 2_589_408;

const DF_5994_PER_10MIN: u64 = 35_964;
const DF_5994_PER_MIN: u64 = 3_596;
const DF_5994_DROP_PER_10MIN: u64 = 36;
const DF_5994_MAX_24H_FRAMES: u64 = 5_178_816;

/// Errors returned when constructing, parsing, or converting SMPTE timecodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimecodeError {
    /// Frame index exceeds the 24-hour SMPTE timecode range for the rate.
    OutOfRange,
    /// Timecode specifies a frame label dropped by 29.97 DF or 59.94 DF rules.
    DroppedFrameLabel,
    /// Input string does not match the strict 11-character ASCII `HH:MM:SS[:;]FF` format.
    InvalidFormat,
    /// Frame separator does not match the rate (`;` for drop-frame, `:` for non-drop-frame).
    WrongSeparator,
    /// Clock fields are out of range or `fps` does not match `rate.nominal_fps()`.
    InvalidClock,
    /// Tick rate is zero/non-divisible by fps, or ticks do not fall on a whole frame boundary.
    UnalignedTicks,
    /// Checked integer arithmetic overflowed.
    Overflow,
}

impl fmt::Display for TimecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfRange => write!(f, "timecode frame index exceeds 24-hour range"),
            Self::DroppedFrameLabel => write!(f, "timecode specifies a dropped frame label"),
            Self::InvalidFormat => write!(f, "invalid timecode format (expected HH:MM:SS[:;]FF)"),
            Self::WrongSeparator => write!(f, "timecode separator does not match rate"),
            Self::InvalidClock => write!(f, "invalid timecode clock field or fps"),
            Self::UnalignedTicks => write!(f, "ticks are not aligned to whole frames"),
            Self::Overflow => write!(f, "timecode arithmetic overflow"),
        }
    }
}

impl std::error::Error for TimecodeError {}

/// Standard SMPTE RP 12M timecode frame rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimecodeRate {
    Fps24,
    Fps25,
    Fps30,
    Fps50,
    Fps60,
    Fps2997NonDrop,
    Fps2997Drop,
    Fps5994NonDrop,
    Fps5994Drop,
}

impl TimecodeRate {
    /// Nominal integer frames per second used for timecode label counting.
    #[must_use]
    pub const fn nominal_fps(self) -> u32 {
        match self {
            Self::Fps24 => 24,
            Self::Fps25 => 25,
            Self::Fps30 | Self::Fps2997NonDrop | Self::Fps2997Drop => 30,
            Self::Fps50 => 50,
            Self::Fps60 | Self::Fps5994NonDrop | Self::Fps5994Drop => 60,
        }
    }

    /// Returns `true` for drop-frame rates (`29.97 DF` and `59.94 DF`).
    #[must_use]
    pub const fn is_drop_frame(self) -> bool {
        matches!(self, Self::Fps2997Drop | Self::Fps5994Drop)
    }

    /// Number of frame labels dropped at the start of non-tenth minutes.
    #[must_use]
    pub const fn drop_frames(self) -> u32 {
        match self {
            Self::Fps2997Drop => 2,
            Self::Fps5994Drop => 4,
            _ => 0,
        }
    }

    /// Total number of valid frame indices in a 24-hour span (`0..max_24h_frames()`).
    #[must_use]
    pub const fn max_24h_frames(self) -> u64 {
        match self {
            Self::Fps2997Drop => DF_2997_MAX_24H_FRAMES,
            Self::Fps5994Drop => DF_5994_MAX_24H_FRAMES,
            _ => 24 * 3600 * (self.nominal_fps() as u64),
        }
    }

    /// Maps a supported integer frame rate (`24`, `25`, `30`, `50`, `60`) to its NDF rate.
    #[must_use]
    pub const fn from_integer_fps(fps: u32) -> Option<Self> {
        match fps {
            24 => Some(Self::Fps24),
            25 => Some(Self::Fps25),
            30 => Some(Self::Fps30),
            50 => Some(Self::Fps50),
            60 => Some(Self::Fps60),
            _ => None,
        }
    }

    /// Canonical seconds-to-frames separator (`';'` for DF, `':'` for NDF).
    #[must_use]
    pub const fn separator(self) -> char {
        if self.is_drop_frame() { ';' } else { ':' }
    }
}

/// Validated SMPTE RP 12M timecode value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Timecode {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
    pub rate: TimecodeRate,
}

impl Timecode {
    /// Constructs a validated timecode, rejecting invalid clock values and dropped labels.
    pub fn new(
        hours: u8,
        minutes: u8,
        seconds: u8,
        frames: u8,
        rate: TimecodeRate,
    ) -> Result<Self, TimecodeError> {
        if hours >= 24 || minutes >= 60 || seconds >= 60 || u32::from(frames) >= rate.nominal_fps()
        {
            return Err(TimecodeError::InvalidClock);
        }
        let drop = rate.drop_frames();
        if drop > 0 && seconds == 0 && !minutes.is_multiple_of(10) && u32::from(frames) < drop {
            return Err(TimecodeError::DroppedFrameLabel);
        }
        Ok(Self {
            hours,
            minutes,
            seconds,
            frames,
            rate,
        })
    }

    /// Converts a zero-based frame index into a validated SMPTE timecode.
    pub fn from_frame_index(frame: u64, rate: TimecodeRate) -> Result<Self, TimecodeError> {
        if frame >= rate.max_24h_frames() {
            return Err(TimecodeError::OutOfRange);
        }
        let adjusted = match rate {
            TimecodeRate::Fps2997Drop => {
                drop_adjust(frame, DF_2997_PER_10MIN, DF_2997_PER_MIN, 2, DF_2997_DROP_PER_10MIN)?
            }
            TimecodeRate::Fps5994Drop => {
                drop_adjust(frame, DF_5994_PER_10MIN, DF_5994_PER_MIN, 4, DF_5994_DROP_PER_10MIN)?
            }
            _ => frame,
        };
        let fps = u64::from(rate.nominal_fps());
        let frames = u8::try_from(adjusted % fps).map_err(|_| TimecodeError::Overflow)?;
        let total_seconds = adjusted / fps;
        let seconds = u8::try_from(total_seconds % 60).map_err(|_| TimecodeError::Overflow)?;
        let total_minutes = total_seconds / 60;
        let minutes = u8::try_from(total_minutes % 60).map_err(|_| TimecodeError::Overflow)?;
        let hours = u8::try_from(total_minutes / 60).map_err(|_| TimecodeError::Overflow)?;
        Self::new(hours, minutes, seconds, frames, rate)
    }

    /// Converts this timecode into its zero-based frame index after re-validating fields.
    pub fn to_frame_index(self) -> Result<u64, TimecodeError> {
        let tc = Self::new(self.hours, self.minutes, self.seconds, self.frames, self.rate)?;
        let fps = u64::from(tc.rate.nominal_fps());
        let total_minutes = u64::from(tc.hours)
            .checked_mul(60)
            .and_then(|v| v.checked_add(u64::from(tc.minutes)))
            .ok_or(TimecodeError::Overflow)?;
        let nominal = total_minutes
            .checked_mul(60)
            .and_then(|v| v.checked_add(u64::from(tc.seconds)))
            .and_then(|v| v.checked_mul(fps))
            .and_then(|v| v.checked_add(u64::from(tc.frames)))
            .ok_or(TimecodeError::Overflow)?;
        let drop = u64::from(tc.rate.drop_frames());
        let frame = if drop > 0 {
            let dropped_minutes = total_minutes
                .checked_sub(total_minutes / 10)
                .ok_or(TimecodeError::Overflow)?;
            let dropped = drop
                .checked_mul(dropped_minutes)
                .ok_or(TimecodeError::Overflow)?;
            nominal.checked_sub(dropped).ok_or(TimecodeError::Overflow)?
        } else {
            nominal
        };
        if frame >= tc.rate.max_24h_frames() {
            return Err(TimecodeError::OutOfRange);
        }
        Ok(frame)
    }

    /// Converts frame-aligned `NleTimeline` ticks (`u64`) to a SMPTE timecode.
    ///
    /// Rejects `fps` values that do not match `rate.nominal_fps()` (`InvalidClock`),
    /// zero or non-divisible `ticks_per_sec` and sub-frame `ticks` (`UnalignedTicks`),
    /// and frame indices outside the 24-hour range (`OutOfRange`).
    pub fn from_ticks(
        ticks: u64,
        ticks_per_sec: u64,
        fps: u64,
        rate: TimecodeRate,
    ) -> Result<Self, TimecodeError> {
        if fps == 0 || fps != u64::from(rate.nominal_fps()) {
            return Err(TimecodeError::InvalidClock);
        }
        let frame_ticks = frame_ticks(ticks_per_sec, fps)?;
        if !ticks.is_multiple_of(frame_ticks) {
            return Err(TimecodeError::UnalignedTicks);
        }
        Self::from_frame_index(ticks / frame_ticks, rate)
    }

    /// Converts this timecode into integer `NleTimeline` ticks (`u64`).
    pub fn to_ticks(self, ticks_per_sec: u64) -> Result<u64, TimecodeError> {
        let frame = self.to_frame_index()?;
        let frame_ticks = frame_ticks(ticks_per_sec, u64::from(self.rate.nominal_fps()))?;
        frame.checked_mul(frame_ticks).ok_or(TimecodeError::Overflow)
    }

    /// Parses a strict 11-character ASCII timecode string (`HH:MM:SS:FF` or `HH:MM:SS;FF`).
    pub fn parse(s: &str, rate: TimecodeRate) -> Result<Self, TimecodeError> {
        if !s.is_ascii() || s.len() != 11 {
            return Err(TimecodeError::InvalidFormat);
        }
        let bytes = s.as_bytes();
        if bytes[2] != b':' || bytes[5] != b':' {
            return Err(TimecodeError::InvalidFormat);
        }
        let expected_sep = if rate.is_drop_frame() { b';' } else { b':' };
        match bytes[8] {
            sep if sep == expected_sep => {}
            b':' | b';' => return Err(TimecodeError::WrongSeparator),
            _ => return Err(TimecodeError::InvalidFormat),
        }
        let hours = parse_two_digits(bytes[0], bytes[1])?;
        let minutes = parse_two_digits(bytes[3], bytes[4])?;
        let seconds = parse_two_digits(bytes[6], bytes[7])?;
        let frames = parse_two_digits(bytes[9], bytes[10])?;
        Self::new(hours, minutes, seconds, frames, rate)
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02}:{:02}:{:02}{}{:02}",
            self.hours,
            self.minutes,
            self.seconds,
            self.rate.separator(),
            self.frames
        )
    }
}

fn drop_adjust(
    frame: u64,
    per_10min: u64,
    per_min: u64,
    drop: u64,
    drop_per_10min: u64,
) -> Result<u64, TimecodeError> {
    let d = frame / per_10min;
    let m = frame % per_10min;
    let extra = if m < drop {
        0
    } else {
        let mins = (m - drop) / per_min;
        drop.checked_mul(mins).ok_or(TimecodeError::Overflow)?
    };
    let dropped = drop_per_10min
        .checked_mul(d)
        .and_then(|v| v.checked_add(extra))
        .ok_or(TimecodeError::Overflow)?;
    frame.checked_add(dropped).ok_or(TimecodeError::Overflow)
}

fn frame_ticks(ticks_per_sec: u64, fps: u64) -> Result<u64, TimecodeError> {
    if fps == 0 || ticks_per_sec == 0 || !ticks_per_sec.is_multiple_of(fps) {
        return Err(TimecodeError::UnalignedTicks);
    }
    Ok(ticks_per_sec / fps)
}

fn parse_two_digits(hi: u8, lo: u8) -> Result<u8, TimecodeError> {
    if !hi.is_ascii_digit() || !lo.is_ascii_digit() {
        return Err(TimecodeError::InvalidFormat);
    }
    Ok((hi - b'0') * 10 + (lo - b'0'))
}
