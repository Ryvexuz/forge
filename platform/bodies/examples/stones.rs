//! `stones [HOW MANY] [CORNERS …]`: what stones of many corners cost as large hulls, which are the whole shape,
//! against small ones that keep the corners that matter most. A heap of them falls into a yard.

#[path = "../tests/common/mod.rs"]
mod common;

use std::error::Error;
use std::sync::Arc;
use std::time::Instant;

use bodies::hull::Hull;
use bodies::math::Vec3;
use bodies::shape::Shape;
use bodies::world::NewCollider;
use common::{DT, Dice, at, dynamic, heap, v, world};

fn main() -> Result<(), Box<dyn Error>> {
    let many = std::env::args().nth(1).map_or(Ok(100), |n| n.parse())?;
    println!("corners  as     made, ms   a step, us: best  middle  sinks, mm");
    let corners: Result<Vec<usize>, _> = std::env::args().skip(2).map(|n| n.parse()).collect();
    let corners = Some(corners?).filter(|all| !all.is_empty());
    for corners in corners.unwrap_or(vec![40, 200, 1000, 4096]) {
        let mut dice = Dice(corners as u64);
        let points: Vec<Vec3> = (0..corners)
            .map(|_| dice.turn().rotate_vec(Vec3::X) * v(0.35, 0.25, 0.3))
            .collect();
        for kind in ["small", "large"] {
            let begun = Instant::now();
            let shape = match kind {
                "small" => Shape::Hull(Arc::new(Hull::of(&points)?)),
                _ => Shape::hull(&points)?,
            };
            let made = begun.elapsed().as_secs_f64() * 1e3;
            let mut took = Vec::new();
            let mut deepest = 0f32;
            for _ in 0..3 {
                let mut world = world();
                heap(&mut world, 0, Vec3::ZERO);
                let mut stones = Vec::new();
                for i in 0..many {
                    let (x, z) = ((i % 5) as f32 - 2.0, (i / 5 % 5) as f32 - 2.0);
                    let body = world.add_body(&dynamic(at(x, 1.0 + (i / 25) as f32, z)))?;
                    world.add_collider(body, &NewCollider::new(shape.clone()))?;
                    stones.push(body);
                }
                let begun = Instant::now();
                for _ in 0..180 {
                    world.step(DT)?;
                }
                took.push(begun.elapsed().as_secs_f64() * 1e6 / 180.0);
                for body in stones.iter().filter_map(|&id| world.body(id)) {
                    let low = points.iter().map(|&p| body.pose.point(p).y);
                    deepest = deepest.max(-low.fold(f32::MAX, f32::min));
                }
            }
            took.sort_by(f64::total_cmp);
            println!(
                "{corners:7}  {kind:5}  {made:8.2}  {:17.1} {:7.1}  {:9.1}",
                took[0],
                took[1],
                1e3 * deepest,
            );
        }
    }
    Ok(())
}
