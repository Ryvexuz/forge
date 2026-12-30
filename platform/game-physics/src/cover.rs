//! What the ground is like from place to place.

use crate::types::{BodySpec, BodyType, Error, Shape};
use crate::world::material;
use bodies::body::BodyId;
use bodies::collider::Material;
use foundation::vec::Vec3;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// Tyres hold this well on what has the usual friction, which is where their own grip counts as it
/// is.
const USUAL_FRICTION: f32 = 0.5;

/// How ground answers to what touches it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    /// As [`BodySpec::friction`].
    pub friction: f32,
    /// As [`BodySpec::bounce`].
    pub bounce: f32,
    /// What the grip of tyres is multiplied with.
    pub grip: f32,
}

impl Default for Surface {
    fn default() -> Self {
        let usual = BodySpec::new(Shape::Sphere { radius: 1.0 }, BodyType::Static, Vec3::ZERO);
        Self {
            friction: usual.friction,
            bounce: usual.bounce,
            grip: grip_on(usual.friction),
        }
    }
}

/// How well tyres hold on something that says nothing but its friction.
pub(crate) fn grip_on(friction: f32) -> f32 {
    friction / USUAL_FRICTION
}

impl Surface {
    pub(crate) fn check(&self) -> Result<(), Error> {
        let sound = |value: f32| value.is_finite() && value >= 0.0;
        if sound(self.friction) && sound(self.grip) && (0.0..=1.0).contains(&self.bounce) {
            Ok(())
        } else {
            Err(Error::Invalid("ground surface"))
        }
    }

    fn toward(self, other: Self, part: f32) -> Self {
        let mix = |a: f32, b: f32| a + (b - a) * part;
        Self {
            friction: mix(self.friction, other.friction),
            bounce: mix(self.bounce, other.bounce),
            grip: mix(self.grip, other.grip),
        }
    }
}

/// The surfaces of a tile. Copies share everything.
#[derive(Clone)]
pub(crate) enum Cover {
    Even(Surface),
    /// Points from edge to edge, row by row.
    Grid {
        columns: usize,
        points: Arc<[Surface]>,
    },
}

impl Cover {
    pub fn new(columns: usize, points: Vec<Surface>) -> Result<Self, Error> {
        let rows = points.len().checked_div(columns).unwrap_or(0);
        if columns < 2 || rows < 2 || rows * columns != points.len() {
            return Err(Error::Invalid("ground surfaces"));
        }
        points.iter().try_for_each(Surface::check)?;
        let first = points[0];
        Ok(if points.iter().all(|point| *point == first) {
            Self::Even(first)
        } else {
            let points = points.into();
            Self::Grid { columns, points }
        })
    }

    /// What the engine has to know: the materials, and which of them each point is of. No points if
    /// it is the same everywhere.
    pub fn materials(&self) -> (Vec<Material>, usize, Vec<u16>) {
        let (columns, points) = match self {
            Self::Even(surface) => {
                let one = material(surface.friction, surface.bounce);
                return (vec![one], 0, Vec::new());
            }
            Self::Grid { columns, points } => (*columns, points),
        };
        // Rounded only if there are more different ones than can be told apart.
        let mut fine: Option<f32> = None;
        loop {
            let mut known = BTreeMap::new();
            let mut materials = Vec::new();
            let numbers = points.iter().map(|surface| {
                let round = |value: f32| match fine {
                    Some(fine) => (value * fine).round() / fine,
                    None => value,
                };
                let [friction, bounce] = [surface.friction, surface.bounce].map(round);
                *(known.entry([friction, bounce].map(f32::to_bits))).or_insert_with(|| {
                    materials.push(material(friction, bounce));
                    materials.len() - 1
                })
            });
            let numbers: Vec<usize> = numbers.collect();
            if materials.len() <= usize::from(u16::MAX) + 1 {
                let numbers = numbers.into_iter().map(|n| n as u16).collect();
                return (materials, columns, numbers);
            }
            fine = Some(fine.map_or(256.0, |fine| fine * 0.5));
        }
    }

    /// At a place given as parts of the tile, 0 to 1 along x and z.
    fn at(&self, part: [f32; 2]) -> Surface {
        match self {
            Self::Even(surface) => *surface,
            Self::Grid { columns, points } => {
                let sides = [*columns, points.len() / columns];
                let [(i, u), (j, v)] = [0, 1].map(|axis| {
                    let cells = sides[axis] - 1;
                    let along = (part[axis] * cells as f32).clamp(0.0, cells as f32);
                    let cell = (along as usize).min(cells - 1);
                    (cell, along - cell as f32)
                });
                let row = |j: usize| {
                    let first = j * columns + i;
                    points[first].toward(points[first + 1], u)
                };
                row(j).toward(row(j + 1), v)
            }
        }
    }
}

/// A cover where its tile lies.
pub(crate) struct Laid {
    pub cover: Cover,
    /// The middle of the tile.
    pub middle: Vec3,
    pub size: [f32; 2],
}

impl Laid {
    pub fn at(&self, x: f32, z: f32) -> Surface {
        let [wide, deep] = self.size;
        self.cover.at([
            (x - self.middle.x) / wide + 0.5,
            (z - self.middle.z) / deep + 0.5,
        ])
    }
}

/// Every tile of ground, by its body. Only ever looked up.
pub(crate) type Covers = HashMap<BodyId, Laid>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_that_are_alike_share_a_material() {
        let like = |friction: f32| Surface {
            friction,
            ..Surface::default()
        };
        let (ice, rock) = (like(0.0), like(1.0));
        let cover = Cover::new(3, vec![ice, ice, rock, ice, ice, rock]).unwrap();
        let (materials, columns, points) = cover.materials();
        assert_eq!((columns, points), (3, vec![0, 0, 1, 0, 0, 1]));
        let frictions: Vec<f32> = materials.iter().map(|m| m.friction).collect();
        assert_eq!(frictions, [0.0, 1.0]);
        // More of them than there are numbers for.
        let points = (0..80_000).map(|i| like(i as f32 * 1e-5)).collect();
        let (materials, _, points) = Cover::new(400, points).unwrap().materials();
        assert!(materials.len() < 300);
        for (i, &number) in points.iter().enumerate() {
            let friction = materials[usize::from(number)].friction;
            assert!((friction - i as f32 * 1e-5).abs() < 0.0021);
        }
    }
}
