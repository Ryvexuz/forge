//! Looking for a good place, such as one where nobody sees somebody.

use foundation::vec::Vec3;

use crate::def::Goal;
use crate::test::is_name;

/// What a good place is like.
#[derive(Clone, Debug, PartialEq)]
pub struct SpotsDef {
    /// In whose surroundings it is. `None` is where the character stands.
    pub around: Option<Goal>,
    /// The nearest and the furthest it may be, in metres.
    pub within: [f32; 2],
    /// Nobody under this name may see somebody there.
    pub hidden_from: Option<String>,
    /// From there the one under this name has to be in sight.
    pub seeing: Option<String>,
    /// Better the nearer it is to this.
    pub near: Option<String>,
    /// Better the further it is from this.
    pub away_from: Option<String>,
    /// Metres that it has to be away from where others of the same group are or go.
    pub apart: f32,
    /// How many places are looked at.
    pub tries: u32,
}

impl Default for SpotsDef {
    fn default() -> Self {
        Self {
            around: None,
            within: [0.0, 10.0],
            hidden_from: None,
            seeing: None,
            near: None,
            away_from: None,
            apart: 0.0,
            tries: 24,
        }
    }
}

impl SpotsDef {
    pub(crate) fn check(&self) -> Result<(), String> {
        let [least, most] = self.within;
        if !(least >= 0.0 && least <= most && most <= 10_000.0 && most > 0.0) {
            return Err("`within`: needs two distances, the smaller one first".into());
        }
        if !(0.0..=1000.0).contains(&self.apart) {
            return Err("`apart`: needs 0 to 1000".into());
        }
        if !(1..=256).contains(&self.tries) {
            return Err("`tries`: needs 1 to 256".into());
        }
        let around = match &self.around {
            Some(Goal::Key(key)) => Some(key),
            _ => None,
        };
        let names = [
            around,
            self.hidden_from.as_ref(),
            self.seeing.as_ref(),
            self.near.as_ref(),
            self.away_from.as_ref(),
        ];
        match names.into_iter().flatten().all(|name| is_name(name)) {
            true => Ok(()),
            false => Err("needs names of letters, digits and _".into()),
        }
    }
}

/// A place that can be stood on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub at: Vec3,
    /// Metres of the way there, where that is known. Shorter ones are a little better.
    pub way: Option<f32>,
}

/// The best of some places around `middle`. `place` finds what is under a name, and `sees` whether
/// somebody at a place and the one under a name see each other. That is asked for the best places
/// first, because it is what takes time. `others` are places that are taken.
pub fn best_spot(
    def: &SpotsDef,
    middle: Vec3,
    spots: impl IntoIterator<Item = Spot>,
    others: &[Vec3],
    place: impl Fn(&str) -> Option<Vec3>,
    mut sees: impl FnMut(Vec3, &str) -> bool,
) -> Option<Vec3> {
    let [least, most] = def.within;
    let near = def.near.as_deref().and_then(&place);
    let away = def.away_from.as_deref().and_then(&place);
    // What has to be seen or not has to be somewhere first.
    for key in [&def.hidden_from, &def.seeing].into_iter().flatten() {
        place(key)?;
    }
    let mut good: Vec<(f32, Vec3)> = (spots.into_iter())
        .filter_map(|spot| {
            let far = (spot.at - middle).length();
            let free = |other: &Vec3| (spot.at - *other).length() >= def.apart;
            // The height of a step more or less does not count.
            if far < least - 0.05 || far > most + 0.05 || !others.iter().all(free) {
                return None;
            }
            let share =
                |from: Option<Vec3>| from.map_or(0.0, |from| (spot.at - from).length() / most);
            let way = spot.way.unwrap_or(far) / most;
            Some((share(near) - share(away) + 0.1 * way, spot.at))
        })
        .collect();
    good.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut good = good.into_iter().map(|(_, at)| at);
    good.find(|&at| {
        def.hidden_from.as_ref().is_none_or(|key| !sees(at, key))
            && def.seeing.as_ref().is_none_or(|key| sees(at, key))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ring() -> Vec<Spot> {
        let at = |n: i32| Vec3::new((n % 5 - 2) as f32 * 2.0, 0.0, (n / 5 - 2) as f32 * 2.0);
        (0..25)
            .map(|n| Spot {
                at: at(n),
                way: None,
            })
            .collect()
    }

    #[test]
    fn cover_is_where_nobody_looks() {
        let def = SpotsDef {
            within: [1.0, 6.0],
            hidden_from: Some("foe".into()),
            near: Some("foe".into()),
            ..SpotsDef::default()
        };
        let foe = Vec3::new(10.0, 0.0, 0.0);
        let place = |key: &str| (key == "foe").then_some(foe);
        // A wall hides everything with z over 1.
        let mut asked = 0;
        let mut sees = |at: Vec3, _: &str| {
            asked += 1;
            at.z <= 1.0
        };
        let found = best_spot(&def, Vec3::ZERO, ring(), &[], place, &mut sees);
        assert_eq!(found, Some(Vec3::new(4.0, 0.0, 2.0)));
        assert!(asked < 12, "{asked}");
        // Somebody is there already.
        let def = SpotsDef { apart: 1.5, ..def };
        let taken = [Vec3::new(4.5, 0.0, 2.5)];
        let found = best_spot(&def, Vec3::ZERO, ring(), &taken, place, |at, _| at.z <= 1.0);
        assert_eq!(found, Some(Vec3::new(4.0, 0.0, 4.0)));
        assert_eq!(
            best_spot(&def, Vec3::ZERO, ring(), &[], place, |_, _| true),
            None
        );
        assert_eq!(
            best_spot(&def, Vec3::ZERO, ring(), &[], |_| None, |_, _| false),
            None
        );
    }

    #[test]
    fn far_away_and_not_too_near() {
        let def = SpotsDef {
            within: [3.0, 5.0],
            away_from: Some("foe".into()),
            ..SpotsDef::default()
        };
        let place = |_: &str| Some(Vec3::new(3.0, 0.0, 0.5));
        let found = best_spot(&def, Vec3::ZERO, ring(), &[], place, |_, _| {
            panic!("no need")
        });
        assert_eq!(found, Some(Vec3::new(-4.0, 0.0, -2.0)));
    }
}
