//! Hands the water of a [`Picture`](super::Picture) to the renderer.

use std::sync::Arc;

use foundation::vec::Vec3;
use gpu::scene::{River, RiverBank, Water, WaterShape};
use live_link::level_document::WaterKind;
use live_link::water::{Bank, Basin};

/// Water at the moment of the picture.
#[derive(Clone, Debug)]
pub struct ShownWater {
    pub basin: Arc<Basin>,
    /// Seconds. The same waves are there as for whatever floats at that time.
    pub time: f64,
}

/// What the renderer has of the water, and what it draws in this frame.
#[derive(Default)]
pub(super) struct Pools {
    /// Each river as the level and as the renderer has it.
    rivers: Vec<(Arc<[Bank]>, Arc<River>)>,
    pub waters: Vec<Water>,
}

impl Pools {
    pub fn collect(&mut self, shown: &[ShownWater], eye: Vec3) {
        let here = |banks: &Arc<[Bank]>| {
            let mut rivers = shown.iter().filter_map(|water| water.basin.river());
            rivers.any(|other| Arc::ptr_eq(other, banks))
        };
        self.rivers.retain(|(banks, _)| here(banks));
        self.waters.clear();
        for water in shown {
            let shape = self.shape(&water.basin);
            self.waters.push(look(water, shape, eye));
        }
    }

    fn shape(&mut self, basin: &Basin) -> WaterShape {
        if let Some(banks) = basin.river() {
            let known = (self.rivers.iter()).find(|(other, _)| Arc::ptr_eq(other, banks));
            if let Some((_, river)) = known {
                return WaterShape::River(river.clone());
            }
            let river = Arc::new(River::new(&banks.iter().map(bank).collect::<Vec<_>>()));
            self.rivers.push((banks.clone(), river.clone()));
            return WaterShape::River(river);
        }
        match basin.lake() {
            Some((middle, right, half)) => WaterShape::Lake {
                middle: Vec3::from(middle).to_array(),
                right: right.map(|v| v as f32),
                half: half.map(|v| v as f32),
            },
            None => WaterShape::Sea(basin.middle().y as f32),
        }
    }
}

fn bank(bank: &Bank) -> RiverBank {
    RiverBank {
        at: Vec3::from(bank.at).to_array(),
        right: [bank.right.x as f32, bank.right.z as f32],
        half: bank.half as f32,
        along: bank.along as f32,
    }
}

fn look(shown: &ShownWater, shape: WaterShape, eye: Vec3) -> Water {
    let (basin, time) = (&shown.basin, shown.time);
    let water = &basin.water;
    let [x, y, z] = eye.to_array().map(f64::from);
    // Below the ground of the water it is dry.
    let here = basin.surface(x, z, time).map(|found| found.still);
    let at_eye = here.filter(|still| y > still - f64::from(water.deep));
    let flow = match water.kind {
        WaterKind::River { .. } => [water.flow[0], 0.0],
        _ => [basin.flow().x as f32, basin.flow().z as f32],
    };
    Water {
        shape,
        waves: basin
            .swell
            .as_ref()
            .map_or_else(Default::default, |swell| swell.shown(time)),
        time,
        flow,
        color: water.color,
        clear: water.clear,
        foam: water.foam,
        at_eye: at_eye.map(|still| still as f32),
    }
}
