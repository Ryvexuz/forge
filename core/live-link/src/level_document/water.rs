//! Water: the sea, lakes, and rivers along the path of their entity. [`crate::water`] says where its
//! surface is at some moment.

use std::fmt::Write as _;

use super::text::{Line, Read, number, numbers};
use super::validate::{Checked, at_least_zero, between, finite, malformed, positive};
use crate::level::LevelError;

/// Waves are at most so much of their length high. Steeper ones would break.
pub const STEEPEST_WAVES: f32 = 0.14;

/// Water that things float in. Its surface is as high as its entity, or its path.
#[derive(Clone, Debug, PartialEq)]
pub struct Water {
    pub kind: WaterKind,
    /// Metres from the surface to where it ends. What is below that is dry, such as a tunnel.
    pub deep: f32,
    /// Metres per second to the right of the entity and backwards. A river flows along its path,
    /// which is the first of the two.
    pub flow: [f32; 2],
    pub waves: Option<Waves>,
    /// Linear RGB of deep water in white light.
    pub color: [f32; 3],
    /// Metres after which most of what is behind the water has its colour.
    pub clear: f32,
    /// White water along shores, from 0 to 1.
    pub foam: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WaterKind {
    /// Wherever the ground is lower.
    Sea,
    /// Full side lengths, across and along the entity.
    Lake([f32; 2]),
    /// As wide as the path of its entity. With a bed, the ground is dug out below it, and goes back
    /// to its own height within so many metres beside it.
    River { bed: Option<f32> },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Waves {
    /// Metres from the lowest to the highest place that they can reach.
    pub height: f32,
    /// Metres from one crest of the longest to the next.
    pub length: f32,
    /// Degrees that they go to the left of -Z in the world.
    pub to: f32,
}

impl Water {
    /// How deep the sea is if nobody says it.
    pub const DEEP_SEA: f32 = 1_000.0;
    pub const DEEP_LAKE: f32 = 20.0;
    pub const DEEP_RIVER: f32 = 2.0;

    pub fn new(kind: WaterKind) -> Self {
        Self {
            kind,
            deep: Self::usual_depth(kind),
            flow: [0.0; 2],
            waves: None,
            color: [0.01, 0.045, 0.05],
            clear: 6.0,
            foam: 0.5,
        }
    }

    pub const fn usual_depth(kind: WaterKind) -> f32 {
        match kind {
            WaterKind::Sea => Self::DEEP_SEA,
            WaterKind::Lake(_) => Self::DEEP_LAKE,
            WaterKind::River { .. } => Self::DEEP_RIVER,
        }
    }

    /// Whether the ground has its bed.
    pub fn digs(&self) -> bool {
        matches!(self.kind, WaterKind::River { bed: Some(_) })
    }

    pub fn is_river(&self) -> bool {
        matches!(self.kind, WaterKind::River { .. })
    }

    pub(super) fn write(&self) -> String {
        let usual = Self::new(self.kind);
        let mut line = match self.kind {
            WaterKind::Sea => "water sea".to_owned(),
            WaterKind::Lake(size) => format!("water lake {}", numbers(&size)),
            WaterKind::River { .. } => "water river".to_owned(),
        };
        if let WaterKind::River { bed: Some(fade) } = self.kind {
            let _ = write!(line, " bed {}", number(fade));
        }
        if self.deep != usual.deep {
            let _ = write!(line, " deep {}", number(self.deep));
        }
        if self.flow != usual.flow {
            let _ = match self.is_river() {
                true => write!(line, " flow {}", number(self.flow[0])),
                false => write!(line, " flow {}", numbers(&self.flow)),
            };
        }
        if let Some(waves) = &self.waves {
            let sizes = numbers(&[waves.height, waves.length]);
            let _ = write!(line, " waves {sizes}");
            if waves.to != 0.0 {
                let _ = write!(line, " to {}", number(waves.to));
            }
        }
        if self.color != usual.color {
            let _ = write!(line, " color {}", numbers(&self.color));
        }
        if self.clear != usual.clear {
            let _ = write!(line, " clear {}", number(self.clear));
        }
        if self.foam != usual.foam {
            let _ = write!(line, " foam {}", number(self.foam));
        }
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let kind = match line.choose(["sea", "lake", "river"]) {
            Some("sea") => WaterKind::Sea,
            Some("lake") => WaterKind::Lake(line.floats("a size")?),
            Some(_) => WaterKind::River {
                bed: match line.take("bed") {
                    true => Some(line.parse("a distance")?),
                    false => None,
                },
            },
            None => return Err(line.error("water is `sea`, `lake X Z` or `river`")),
        };
        let mut water = Self::new(kind);
        if line.take("deep") {
            water.deep = line.parse("a depth")?;
        }
        if line.take("flow") {
            water.flow = match water.is_river() {
                true => [line.parse("a speed")?, 0.0],
                false => line.floats("a velocity to the right and backwards")?,
            };
        }
        if line.take("waves") {
            let [height, length] = line.floats("the height and length of waves")?;
            let to = match line.take("to") {
                true => line.parse("an angle")?,
                false => 0.0,
            };
            water.waves = Some(Waves { height, length, to });
        }
        if line.take("color") {
            water.color = line.floats("a colour")?;
        }
        if line.take("clear") {
            water.clear = line.parse("a distance")?;
        }
        if line.take("foam") {
            water.foam = line.parse("a share")?;
        }
        Ok(water)
    }

    pub(super) fn check(&self, at: &str, has_path: bool) -> Checked {
        positive(format_args!("{at} water depth"), &[self.deep])?;
        positive(format_args!("{at} water clear"), &[self.clear])?;
        finite(format_args!("{at} water flow"), &self.flow)?;
        at_least_zero(format_args!("{at} water colour"), &self.color)?;
        between(format_args!("{at} water foam"), self.foam, 0.0, 1.0)?;
        match self.kind {
            WaterKind::Sea => {}
            WaterKind::Lake(size) => positive(format_args!("{at} lake"), &size)?,
            WaterKind::River { bed } => {
                at_least_zero(format_args!("{at} river bed"), bed.as_slice())?;
                if !has_path {
                    return Err(malformed(format!(
                        "{at} is a river, which needs a `path` to flow along"
                    )));
                }
            }
        }
        let Some(waves) = &self.waves else {
            return Ok(());
        };
        positive(format_args!("{at} waves"), &[waves.height, waves.length])?;
        finite(format_args!("{at} waves"), &[waves.to])?;
        if waves.height > waves.length * STEEPEST_WAVES {
            return Err(LevelError::OutOfRange(format!(
                "{at} has waves {} m high and {} m long; they break when they are higher than {} \
                 times their length",
                waves.height, waves.length, STEEPEST_WAVES
            )));
        }
        Ok(())
    }
}
