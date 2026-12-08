//! Vector path commands, fill rules, and coordinate validation.

use std::fmt;

/// Maximum allowed absolute coordinate magnitude in user space.
pub const MAX_COORD: f32 = 1.0e9;

/// Fill rule for rasterizing closed paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// Individual path segment command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCmd {
    MoveTo { x: f32, y: f32 },
    LineTo { x: f32, y: f32 },
    QuadTo { cx: f32, cy: f32, x: f32, y: f32 },
    CubicTo {
        c1x: f32,
        c1y: f32,
        c2x: f32,
        c2y: f32,
        x: f32,
        y: f32,
    },
    ArcTo {
        rx: f32,
        ry: f32,
        x_axis_rotation_deg: f32,
        large_arc: bool,
        sweep: bool,
        x: f32,
        y: f32,
    },
    Close,
}

/// Errors produced when validating paths or parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    NonFiniteCoordinate,
    CoordinateOutOfRange,
    InvalidTolerance,
    InvalidMatrix,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteCoordinate => write!(f, "path contains NaN or infinite coordinate"),
            Self::CoordinateOutOfRange => write!(f, "path coordinate magnitude exceeds 1e9"),
            Self::InvalidTolerance => write!(f, "flattening tolerance must be finite and > 0"),
            Self::InvalidMatrix => write!(f, "transform matrix contains NaN or infinity"),
        }
    }
}

impl std::error::Error for PathError {}

/// A vector path made of [`PathCmd`] segments.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Path {
    pub cmds: Vec<PathCmd>,
}

impl Path {
    #[must_use]
    pub const fn new() -> Self {
        Self { cmds: Vec::new() }
    }

    #[must_use]
    pub const fn from_cmds(cmds: Vec<PathCmd>) -> Self {
        Self { cmds }
    }

    pub fn push(&mut self, cmd: PathCmd) {
        self.cmds.push(cmd);
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        self.cmds.push(PathCmd::MoveTo { x, y });
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        self.cmds.push(PathCmd::LineTo { x, y });
    }

    pub fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.cmds.push(PathCmd::QuadTo { cx, cy, x, y });
    }

    pub fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.cmds.push(PathCmd::CubicTo {
            c1x,
            c1y,
            c2x,
            c2y,
            x,
            y,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn arc_to(
        &mut self,
        rx: f32,
        ry: f32,
        x_axis_rotation_deg: f32,
        large_arc: bool,
        sweep: bool,
        x: f32,
        y: f32,
    ) {
        self.cmds.push(PathCmd::ArcTo {
            rx,
            ry,
            x_axis_rotation_deg,
            large_arc,
            sweep,
            x,
            y,
        });
    }

    pub fn close(&mut self) {
        self.cmds.push(PathCmd::Close);
    }

    /// Validates that every coordinate and parameter in the path is finite and within `[-1e9, 1e9]`.
    pub fn validate(&self) -> Result<(), PathError> {
        let check = |v: f32| -> Result<(), PathError> {
            if !v.is_finite() {
                return Err(PathError::NonFiniteCoordinate);
            }
            if v.abs() > MAX_COORD {
                return Err(PathError::CoordinateOutOfRange);
            }
            Ok(())
        };

        for cmd in &self.cmds {
            match *cmd {
                PathCmd::MoveTo { x, y } | PathCmd::LineTo { x, y } => {
                    check(x)?;
                    check(y)?;
                }
                PathCmd::QuadTo { cx, cy, x, y } => {
                    check(cx)?;
                    check(cy)?;
                    check(x)?;
                    check(y)?;
                }
                PathCmd::CubicTo {
                    c1x,
                    c1y,
                    c2x,
                    c2y,
                    x,
                    y,
                } => {
                    check(c1x)?;
                    check(c1y)?;
                    check(c2x)?;
                    check(c2y)?;
                    check(x)?;
                    check(y)?;
                }
                PathCmd::ArcTo {
                    rx,
                    ry,
                    x_axis_rotation_deg,
                    x,
                    y,
                    ..
                } => {
                    check(rx)?;
                    check(ry)?;
                    check(x_axis_rotation_deg)?;
                    check(x)?;
                    check(y)?;
                }
                PathCmd::Close => {}
            }
        }
        Ok(())
    }
}
