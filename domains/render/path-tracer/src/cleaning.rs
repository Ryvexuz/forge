//! What our own net (`mediaio::clean_net`) needs to clean a picture: the samples in two halves, so that one
//! says how wrong the other is.

use gpu::clean_net::CleanNet;
use gpu::compute_rt::RtRenderOutput;
use mediaio::clean_net::{Net, Seen};
use threads::Pool;

/// A picture of the first samples and one of all, both means.
type Pixels = Vec<[f32; 4]>;

/// Two pictures of different samples as one of all of them.
pub(crate) fn together(first: &RtRenderOutput, mut second: RtRenderOutput) -> RtRenderOutput {
    let (a, b) = (first.total_samples as f32, second.total_samples as f32);
    let (a, b) = (a / (a + b), b / (a + b));
    let mean = |to: &mut Option<Pixels>, from: &Option<Pixels>| {
        for (to, from) in to.iter_mut().flatten().zip(from.iter().flatten()) {
            *to = std::array::from_fn(|k| from[k] * a + to[k] * b);
        }
    };
    mean(&mut second.hdr_rgba32f, &first.hdr_rgba32f);
    mean(&mut second.albedo_aov, &first.albedo_aov);
    // Normals and depths count by how often something was hit.
    if let (Some(to), Some(depth), Some(from), Some(before)) = (
        &mut second.normal_aov,
        &mut second.depth_aov,
        &first.normal_aov,
        &first.depth_aov,
    ) {
        for (((to, depth), from), before) in to.iter_mut().zip(depth).zip(from).zip(before) {
            let (x, y) = (from[3] * a, to[3] * b);
            let hits = x + y;
            if hits > 0.0 {
                let sum: [f32; 3] = std::array::from_fn(|k| from[k] * x + to[k] * y);
                let long = (sum[0] * sum[0] + sum[1] * sum[1] + sum[2] * sum[2]).sqrt();
                let one = if long > 0.0 { 1.0 / long } else { 0.0 };
                *to = [sum[0] * one, sum[1] * one, sum[2] * one, hits.min(1.0)];
                *depth = (before * x + *depth * y) / hits;
            }
        }
    }
    second.total_samples += first.total_samples;
    count(first, &mut second);
    second
}

/// Rays and time of both.
pub(crate) fn count(first: &RtRenderOutput, second: &mut RtRenderOutput) {
    second.total_rays += first.total_rays;
    second.wall_ms += first.wall_ms;
    second.mrays_per_sec = second.total_rays as f64 / 1e3 / second.wall_ms.max(1e-6);
}

/// What the samples after the first `some` saw, if `mean` is that of all of them.
pub(crate) fn rest(mean: &[[f32; 4]], first: &[[f32; 4]], some: u32, all: u32) -> Pixels {
    let (some, left, all) = (some as f32, (all - some) as f32, all as f32);
    mean.iter()
        .zip(first)
        .map(|(m, f)| std::array::from_fn(|k| ((m[k] * all - f[k] * some) / left).max(0.0)))
        .collect()
}

/// A picture with noise and all that the tracer knows of it.
pub(crate) struct Noisy<'a> {
    pub wide: u32,
    pub samples: u32,
    /// What each half of the samples saw; with one sample there is only one.
    pub halves: (&'a [[f32; 4]], Option<&'a [[f32; 4]]>),
    pub albedo: &'a [[f32; 4]],
    pub normal: &'a [[f32; 4]],
    pub depth: &'a [f32],
    /// Whether there is no lens that blurs what is out of focus.
    pub sharp: bool,
}

/// The picture without noise, and where that was done. It is done on the processor if there is no `card` or the
/// card cannot do it.
pub(crate) fn clean(
    noisy: &Noisy<'_>,
    card: Option<&CleanNet>,
) -> Result<(Vec<f32>, String), String> {
    let three = |all: &[[f32; 4]]| all.iter().map(|c| [c[0], c[1], c[2]]).collect::<Vec<_>>();
    let halves = (three(noisy.halves.0), noisy.halves.1.map(three));
    let (albedo, normal) = (three(noisy.albedo), three(noisy.normal));
    let seen = Seen {
        wide: noisy.wide as usize,
        halves: (&halves.0, halves.1.as_deref()),
        albedo: &albedo,
        normal: &normal,
        depth: noisy.depth,
        sharp: noisy.sharp,
    };
    let pool = Pool::shared();
    let on_card = card.map(|card| card.clean(&seen, noisy.samples, &pool));
    let (cleaned, place) = match on_card {
        Some(Ok(cleaned)) => (cleaned, "on the graphics card".to_owned()),
        other => {
            let why = match other {
                Some(Err(e)) => format!("on the processor, as the graphics card could not: {e}"),
                _ => "on the processor".to_owned(),
            };
            (Net::ours().clean(&seen, noisy.samples, &pool)?, why)
        }
    };
    let flat = cleaned
        .iter()
        .flat_map(|c| [c[0], c[1], c[2], 1.0])
        .collect();
    Ok((flat, place))
}
