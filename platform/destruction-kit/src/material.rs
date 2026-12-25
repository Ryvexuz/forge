//! What a breakable object is made of and what holds it.

use crate::fracture::Fractured;
use foundation::vec::Vec3;
use game_physics::Layer;

#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    /// Impulse per square metre of shared face that breaks a bond, in N·s/m²,
    /// for the cuts of each level. The last holds for deeper ones. Stronger
    /// deeper levels make light blows chip off large chunks and heavy ones
    /// shatter them.
    pub strength: Vec<f32>,
    /// Stresses a joint can bear under the object's own weight, in pascals.
    /// Infinite for both means that only loss of contact lets things fall.
    pub tension: f32,
    pub shear: f32,
    /// A blow damages the bonds within this distance, less the further off.
    pub reach: f32,
    /// Impacts weaker than this do nothing, in newton seconds. Neither does a
    /// contact closing slower than half a metre a second, however heavy.
    pub threshold: f32,
    pub friction: f32,
    pub bounce: f32,
    pub layer: Layer,
}

impl Default for Material {
    /// Something like weak concrete.
    fn default() -> Self {
        Self {
            strength: vec![600.0, 1500.0],
            tension: f32::INFINITY,
            shear: f32::INFINITY,
            reach: 0.5,
            threshold: 5.0,
            friction: 0.6,
            bounce: 0.0,
            layer: Layer::default(),
        }
    }
}

/// Which pieces are fixed to the world, in the object's own space.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Anchor {
    /// Nothing: the object is loose.
    #[default]
    None,
    /// What reaches down to this height or below.
    Below(f32),
    /// What reaches into any of these boxes, each given by two corners.
    Within(Vec<(Vec3, Vec3)>),
    /// These pieces and all that they are cut into.
    Pieces(Vec<usize>),
}

/// A model ready to be broken. Share one between all the objects made of it.
#[derive(Debug, Clone)]
pub struct Breakable {
    pub shape: Fractured,
    pub material: Material,
    /// Per piece.
    pub(crate) anchored: Vec<bool>,
}

impl Breakable {
    pub fn new(shape: Fractured, material: Material, anchor: &Anchor) -> Self {
        let anchored = shape
            .pieces
            .iter()
            .enumerate()
            .map(|(i, piece)| match anchor {
                Anchor::None => false,
                Anchor::Below(height) => piece.mesh.positions.iter().any(|p| p.y <= *height),
                Anchor::Within(boxes) => boxes.iter().any(|(low, high)| {
                    let (mut from, mut to) = match piece.mesh.positions.first() {
                        Some(&p) => (p, p),
                        None => return false,
                    };
                    for &p in &piece.mesh.positions {
                        from = Vec3::new(from.x.min(p.x), from.y.min(p.y), from.z.min(p.z));
                        to = Vec3::new(to.x.max(p.x), to.y.max(p.y), to.z.max(p.z));
                    }
                    from.x <= high.x
                        && to.x >= low.x
                        && from.y <= high.y
                        && to.y >= low.y
                        && from.z <= high.z
                        && to.z >= low.z
                }),
                Anchor::Pieces(named) => {
                    let mut at = Some(i);
                    while let Some(piece) = at {
                        if named.contains(&piece) {
                            return true;
                        }
                        at = shape.pieces[piece].parent;
                    }
                    false
                }
            })
            .collect();
        Self {
            shape,
            material,
            anchored,
        }
    }

    /// Whether this piece is fixed to the world.
    pub fn is_anchored(&self, piece: usize) -> bool {
        self.anchored.get(piece).copied().unwrap_or(false)
    }

    pub(crate) fn strength(&self, level: usize) -> f64 {
        let at = level
            .saturating_sub(1)
            .min(self.material.strength.len().saturating_sub(1));
        self.material
            .strength
            .get(at)
            .map_or(f64::MAX, |&s| f64::from(s).max(1e-6))
    }
}
