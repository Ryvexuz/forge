//! Little-endian numbers in and out of files that may come from anyone: every
//! count is checked against what is left to read before anything is set aside
//! for it, and every number against what it may be.

use foundation::vec::{DVec3, Vec3};
use std::fmt;

/// Why saved data cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// Not data of this kind at all.
    Format,
    /// Made by a version of the format that this code does not read.
    Version(u32),
    /// It ends in the middle of something.
    Truncated,
    /// A size or count beyond the limit, named.
    TooLarge(&'static str),
    /// A value that cannot be right, named.
    Invalid(&'static str),
    /// Physics would not take what it describes.
    World(game_physics::Error),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format => f.write_str("not a file of this kind"),
            Self::Version(v) => write!(f, "format version {v} is not one this code reads"),
            Self::Truncated => f.write_str("the data ends too soon"),
            Self::TooLarge(what) => write!(f, "too large: {what}"),
            Self::Invalid(what) => write!(f, "invalid {what}"),
            Self::World(e) => write!(f, "physics refused it: {e}"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<game_physics::Error> for LoadError {
    fn from(e: game_physics::Error) -> Self {
        Self::World(e)
    }
}

/// Coordinates, speeds and the like further out than this are refused: a
/// thousand kilometres, far past where single precision holds a shape.
const FAR: f32 = 1.0e6;

#[derive(Default)]
pub(crate) struct Writer(pub Vec<u8>);

impl Writer {
    pub fn new(magic: &[u8; 8], version: u32) -> Self {
        let mut w = Self(magic.to_vec());
        w.u32(version);
        w
    }

    pub fn u8(&mut self, v: u8) {
        self.0.push(v);
    }

    pub fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    /// An index or count; all of them are far below the limit.
    pub fn size(&mut self, v: usize) {
        self.u32(u32::try_from(v).unwrap_or(u32::MAX));
    }

    pub fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    pub fn vec3(&mut self, v: Vec3) {
        [v.x, v.y, v.z].into_iter().for_each(|v| self.f32(v));
    }

    pub fn dvec3(&mut self, v: DVec3) {
        v.to_array().into_iter().for_each(|v| self.f64(v));
    }
}

pub(crate) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    /// Checks the kind and version of `bytes`, which may be `limit` long.
    pub fn new(
        bytes: &'a [u8],
        magic: &[u8; 8],
        version: u32,
        limit: usize,
    ) -> Result<Self, LoadError> {
        if bytes.len() > limit {
            return Err(LoadError::TooLarge("file"));
        }
        let rest = bytes.strip_prefix(magic).ok_or(LoadError::Format)?;
        let mut r = Self(rest);
        match r.u32()? {
            v if v == version => Ok(r),
            v => Err(LoadError::Version(v)),
        }
    }

    pub fn end(&self) -> Result<(), LoadError> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(LoadError::Invalid("data after the end"))
        }
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], LoadError> {
        let (head, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(LoadError::Truncated)?;
        self.0 = rest;
        Ok(*head)
    }

    pub fn u8(&mut self) -> Result<u8, LoadError> {
        Ok(self.take::<1>()?[0])
    }

    pub fn flag(&mut self) -> Result<bool, LoadError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(LoadError::Invalid("flag")),
        }
    }

    pub fn u16(&mut self) -> Result<u16, LoadError> {
        self.take().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Result<u32, LoadError> {
        self.take().map(u32::from_le_bytes)
    }

    /// How many things follow: no more than `most`, and no more than could be
    /// there at `each` bytes apiece.
    pub fn count(
        &mut self,
        each: usize,
        most: usize,
        what: &'static str,
    ) -> Result<usize, LoadError> {
        let n = self.u32()? as usize;
        if n > most {
            return Err(LoadError::TooLarge(what));
        }
        if n.saturating_mul(each) > self.0.len() {
            return Err(LoadError::Truncated);
        }
        Ok(n)
    }

    /// An index into something `len` long.
    pub fn index(&mut self, len: usize, what: &'static str) -> Result<usize, LoadError> {
        let i = self.u32()? as usize;
        if i < len {
            Ok(i)
        } else {
            Err(LoadError::Invalid(what))
        }
    }

    /// Any number, infinite ones too, but not one that is no number.
    pub fn number(&mut self) -> Result<f32, LoadError> {
        let v = f32::from_le_bytes(self.take()?);
        if v.is_nan() {
            Err(LoadError::Invalid("number"))
        } else {
            Ok(v)
        }
    }

    /// A number within the far limit either way.
    pub fn f32(&mut self) -> Result<f32, LoadError> {
        let v = self.number()?;
        if v.abs() <= FAR {
            Ok(v)
        } else {
            Err(LoadError::Invalid("number"))
        }
    }

    pub fn f64(&mut self) -> Result<f64, LoadError> {
        let v = f64::from_le_bytes(self.take()?);
        if v.abs() <= 1.0e30 {
            Ok(v)
        } else {
            Err(LoadError::Invalid("number"))
        }
    }

    pub fn vec3(&mut self) -> Result<Vec3, LoadError> {
        Ok(Vec3::new(self.f32()?, self.f32()?, self.f32()?))
    }

    pub fn dvec3(&mut self) -> Result<DVec3, LoadError> {
        Ok(DVec3::new(self.f64()?, self.f64()?, self.f64()?))
    }
}
