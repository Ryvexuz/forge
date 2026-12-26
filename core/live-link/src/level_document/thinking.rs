//! Characters that see and hear.

use std::fmt::Write as _;

use super::text::{Line, Read, number};
use super::validate::{Checked, at_least_zero, identifier, malformed};

/// Whom a character sees and hears. A script or its mind says what comes of that.
#[derive(Clone, Debug, PartialEq)]
pub struct Senses {
    /// Metres that it sees. 0 is blind.
    pub sight: f32,
    /// Degrees that it sees, from one side to the other.
    pub angle: f32,
    /// Within this many metres it notices everybody that is in sight, also behind its back.
    pub near: f32,
    /// Seconds in sight until it notices somebody at the end of its sight.
    pub notice: f32,
    /// Times how far a noise carries. 0 is deaf.
    pub hearing: f32,
    /// Seconds until it forgets somebody of whom it senses nothing more.
    pub remember: f32,
    /// Tags of those that count.
    pub of: Vec<String>,
}

impl Default for Senses {
    fn default() -> Self {
        Self {
            sight: 20.0,
            angle: 120.0,
            near: 1.5,
            notice: 0.4,
            hearing: 1.0,
            remember: 8.0,
            of: vec!["player".into()],
        }
    }
}

impl Senses {
    fn numbers(&mut self) -> [(&'static str, &mut f32); 6] {
        [
            ("sight", &mut self.sight),
            ("angle", &mut self.angle),
            ("near", &mut self.near),
            ("notice", &mut self.notice),
            ("hearing", &mut self.hearing),
            ("remember", &mut self.remember),
        ]
    }

    pub(super) fn write(&self) -> String {
        let mut line = "senses".to_owned();
        let (mut own, mut usual) = (self.clone(), Self::default());
        for ((word, value), (_, usual)) in own.numbers().into_iter().zip(usual.numbers()) {
            if value != usual {
                let _ = write!(line, " {word} {}", number(*value));
            }
        }
        let _ = write!(line, " of {}", self.of.join(" "));
        line
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let mut senses = Self::default();
        for (word, value) in senses.numbers() {
            if line.take(word) {
                *value = line.parse(word)?;
            }
        }
        line.keyword("of")?;
        senses.of = vec![line.name("the tag of those it senses")?];
        while line.has_more() {
            senses.of.push(line.name("a tag")?);
        }
        Ok(senses)
    }

    pub(super) fn check(&self, at: &str) -> Checked {
        let numbers = self.clone().numbers().map(|(_, value)| *value);
        at_least_zero(format_args!("{at} senses"), &numbers)?;
        if self.of.is_empty() {
            return Err(malformed(format!("{at} senses need a tag after `of`")));
        }
        self.of.iter().try_for_each(|tag| identifier("tag", tag))
    }
}
