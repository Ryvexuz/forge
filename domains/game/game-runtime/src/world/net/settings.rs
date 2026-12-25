//! `network.toml` next to the levels of a game.

use std::time::Duration;

use foundation::flat_toml::{self, FlatTomlOptions, SectionPolicy};

pub const NETWORK_FILE: &str = "network.toml";

const STEPS: u32 = 60;

/// How a server treats its players.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NetSettings {
    /// With the one at the server, if somebody plays there.
    pub max_players: usize,
    /// A divisor of 60.
    pub snapshots_per_second: u32,
    /// For one player. What does not fit waits for the next snapshot.
    pub bytes_per_second: u32,
    /// Metres beyond which entities are not sent. Infinity sends all of them.
    pub distance: f32,
    /// How far back shots of players may look. Whoever has a slower line has to aim ahead.
    pub rewind: Duration,
    /// How long the entities of a player whose connection broke wait for them.
    pub rejoin: Duration,
}

impl Default for NetSettings {
    fn default() -> Self {
        Self {
            max_players: 16,
            snapshots_per_second: 30,
            bytes_per_second: 64 * 1024,
            distance: f32::INFINITY,
            rewind: Duration::from_millis(400),
            rejoin: Duration::from_secs(30),
        }
    }
}

impl NetSettings {
    /// Reads the file, in which everything may be left out:
    ///
    /// ```toml
    /// max_players = 16
    /// snapshots_per_second = 30
    /// kilobytes_per_second = 64
    /// distance = 200.0
    /// rewind_ms = 400
    /// rejoin_seconds = 30
    /// ```
    pub fn parse(text: &str) -> Result<Self, String> {
        let options = FlatTomlOptions {
            sections: SectionPolicy::Only(&[]),
            ..FlatTomlOptions::default()
        };
        let file = flat_toml::parse(text, &options).map_err(|e| e.to_string())?;
        let known = [
            "max_players",
            "snapshots_per_second",
            "kilobytes_per_second",
            "distance",
            "rewind_ms",
            "rejoin_seconds",
        ];
        let root = &file.root;
        root.reject_unknown_keys(&known)
            .map_err(|e| e.to_string())?;
        let number = |key: &str, least: f64, most: f64, usual: f64| {
            let Some(value) = root.get(key) else {
                return Ok(usual);
            };
            let value = value.as_f64().or(value.as_i64().map(|v| v as f64));
            value
                .filter(|v| (least..=most).contains(v))
                .ok_or_else(|| format!("`{key}` must be a number from {least} to {most}"))
        };
        let usual = Self::default();
        let snapshots = number(
            "snapshots_per_second",
            5.0,
            60.0,
            f64::from(usual.snapshots_per_second),
        )? as u32;
        if !STEPS.is_multiple_of(snapshots) {
            return Err("`snapshots_per_second` must be 5, 6, 10, 12, 15, 20, 30 or 60".to_owned());
        }
        let kilobytes = f64::from(usual.bytes_per_second) / 1024.0;
        let kilobytes = number("kilobytes_per_second", 4.0, 1024.0, kilobytes)?;
        let rewind = number(
            "rewind_ms",
            0.0,
            1000.0,
            usual.rewind.as_secs_f64() * 1000.0,
        )?;
        let rejoin = number("rejoin_seconds", 0.0, 3600.0, usual.rejoin.as_secs_f64())?;
        Ok(Self {
            max_players: number("max_players", 1.0, 256.0, usual.max_players as f64)? as usize,
            snapshots_per_second: snapshots,
            bytes_per_second: (kilobytes * 1024.0) as u32,
            distance: number("distance", 1.0, 1e6, f64::from(usual.distance))? as f32,
            rewind: Duration::from_millis(rewind as u64),
            rejoin: Duration::from_secs(rejoin as u64),
        })
    }

    /// The file that [`Self::parse`] reads.
    pub fn to_text(&self) -> String {
        let mut out = format!(
            "max_players = {}\nsnapshots_per_second = {}\nkilobytes_per_second = {:?}\n\
             rewind_ms = {}\nrejoin_seconds = {}\n",
            self.max_players,
            self.snapshots_per_second,
            f64::from(self.bytes_per_second) / 1024.0,
            self.rewind.as_millis(),
            self.rejoin.as_secs(),
        );
        if self.distance.is_finite() {
            out += &format!("distance = {:?}\n", self.distance);
        }
        out
    }

    /// Steps between two snapshots.
    pub(super) fn interval(&self) -> u32 {
        (STEPS / self.snapshots_per_second.clamp(1, STEPS)).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing_is_as_usual_and_mistakes_are_named() {
        assert_eq!(NetSettings::parse(""), Ok(NetSettings::default()));
        let text = "max_players = 64\nsnapshots_per_second = 20\ndistance = 80.5\nrewind_ms = 0\n";
        let settings = NetSettings::parse(text).unwrap();
        assert_eq!(settings.max_players, 64);
        assert_eq!(settings.interval(), 3);
        assert_eq!(settings.distance, 80.5);
        assert_eq!(settings.rewind, Duration::ZERO);
        for settings in [settings, NetSettings::default()] {
            assert_eq!(NetSettings::parse(&settings.to_text()), Ok(settings));
        }
        for (text, part) in [
            ("max_players = 0", "max_players"),
            ("snapshots_per_second = 25", "20, 30"),
            ("speed = 3", "speed"),
            ("distance = \"far\"", "distance"),
        ] {
            let error = NetSettings::parse(text).unwrap_err();
            assert!(error.contains(part), "{error}");
        }
    }
}
