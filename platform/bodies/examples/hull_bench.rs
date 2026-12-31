//! `hull_bench [CORNERS …]`: how long it takes to make a hull of that many corners.

#[path = "../tests/common/mod.rs"]
mod common;

use std::error::Error;
use std::hint::black_box;
use std::time::Instant;

use bodies::math::Vec3;
use bodies::shape::Shape;
use common::{Dice, v};

fn main() -> Result<(), Box<dyn Error>> {
    let corners: Result<Vec<usize>, _> = std::env::args().skip(1).map(|n| n.parse()).collect();
    println!("corners   made, ms: best   middle");
    for corners in Some(corners?)
        .filter(|all| !all.is_empty())
        .unwrap_or(vec![40, 200, 1000, 4096, 20_000])
    {
        let mut dice = Dice(corners as u64);
        let points: Vec<Vec3> = (0..corners)
            .map(|_| dice.turn().rotate_vec(Vec3::X) * v(0.35, 0.25, 0.3))
            .collect();
        let mut took = Vec::new();
        for _ in 0..(40_000 / corners).clamp(5, 200) {
            let begun = Instant::now();
            black_box(Shape::hull(black_box(&points))?);
            took.push(begun.elapsed().as_secs_f64() * 1e3);
        }
        took.sort_by(f64::total_cmp);
        println!(
            "{corners:7}  {:14.3}  {:7.3}",
            took[0],
            took[took.len() / 2]
        );
    }
    Ok(())
}
