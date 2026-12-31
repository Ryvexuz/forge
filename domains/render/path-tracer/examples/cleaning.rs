//! How well noise is cleaned out of pictures, ours and Intel's Open Image Denoise.
//!
//! `cleaning make FOLDER [SCENE…]`: pictures of all scenes with 1, 4, 16 and 64 samples and what they
//! look like with thousands, on the graphics card, which rests as long as it works;
//! `cleaning lessons FOLDER FROM TO`: scenes with these numbers, put together by chance, to learn from;
//! `cleaning judge FOLDER [SCENE…]`: cleans them in every way and says how far each is from the truth.
//! The pictures go into `FOLDER/SCENE`, one PNG for each way;
//! `FORGE_FILM_WAYS=net,intel` leaves out the other ways,
//! and `FORGE_FILM_NET` is a file with other weights for the ways `net` and `net-on-card`, as
//! `training/pack.py` writes them;
//! `cleaning time FOLDER`: time and memory at 1920 by 1080;
//! `cleaning compare A.png B.png`: FLIP of two pictures, as NVIDIA's program says it.

use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpu::clean_net::CleanNet;
use gpu::compute_rt::{
    GpuPathTracer, RayTracingBackend, RtRenderOptions, RtRenderOutput, RtRenderParams,
};
use mediaio::clean_net::{Net, Seen};
use mediaio::denoise::{
    AovBuffer, DenoiseInput, ImageDenoiser, JointATrousDenoiser, OidnConfig, OidnDenoiser,
    OidnDevicePreference,
};
use mediaio::image::{ColorTag, Image, SampleFormat};
use mediaio::limits::DecodeLimits;
use mediaio::png::{decode_png, encode_png};
use mediaio::visual_eval::{EvalImage, evaluate};
use threads::Pool;

#[path = "../tests/film/mod.rs"]
mod film;
#[path = "../tests/film/judge.rs"]
mod judge;
#[path = "../tests/film/lessons.rs"]
mod lessons;
#[path = "../tests/film/stages.rs"]
mod stages;
use film::V;
use lessons::lesson;
use stages::{NAMES, Stage, stage};

const WIDE: u32 = 960;
const HIGH: u32 = 540;
const SAMPLES: [u32; 4] = [1, 4, 16, 64];
/// So many samples are the truth, and as many more each time that `make` is called again.
const TRUTH: u32 = 4096;
type Any = Box<dyn std::error::Error>;

/// What the tracer knows of a noisy picture.
struct Noisy {
    samples: u32,
    /// Two pictures that each saw half of the samples; the same one twice if there was only one.
    halves: [Vec<V>; 2],
    color: Vec<V>,
    albedo: Vec<V>,
    normal: Vec<V>,
    depth: Vec<f32>,
    /// Whether no lens blurs what is out of focus.
    sharp: bool,
}

impl Noisy {
    fn seen(&self, wide: u32) -> Seen<'_> {
        let [a, b] = &self.halves;
        Seen {
            wide: wide as usize,
            halves: (a, (a != b).then_some(b)),
            albedo: &self.albedo,
            normal: &self.normal,
            depth: &self.depth,
            sharp: self.sharp,
        }
    }
}

// ---------- Making them ----------

fn trace(
    tracer: &mut GpuPathTracer,
    stage: &Stage,
    size: (u32, u32),
    samples: std::ops::Range<u32>,
    seed: u32,
) -> Result<RtRenderOutput, Any> {
    const AT_ONCE: u32 = 2;
    let mut at = samples.start;
    loop {
        let now = AT_ONCE.min(samples.end - at);
        let last = at + now == samples.end;
        let options = RtRenderOptions {
            output_aovs: true,
            readback_display: false,
            ..RtRenderOptions::from(RtRenderParams {
                width: size.0,
                height: size.1,
                samples_per_dispatch: now,
                sample_offset: at,
                max_bounces: stage.bounces,
                base_seed: seed,
                reset_accum: at == samples.start,
                readback_hdr: last,
                ..RtRenderParams::default()
            })
        };
        let begun = Instant::now();
        let out = tracer.render_with_options(&stage.shot.camera, &stage.shot.env, &options)?;
        // At most a second: it may have stood still in between while somebody else measured.
        std::thread::sleep(begun.elapsed().min(Duration::from_secs(1)));
        if last {
            return Ok(out);
        }
        at += now;
    }
}

fn three(all: Option<Vec<[f32; 4]>>) -> Result<Vec<V>, Any> {
    let all = all.ok_or("the graphics card gave no picture")?;
    Ok(all.iter().map(|c| [c[0], c[1], c[2]]).collect())
}

fn save(path: &Path, parts: &[&[f32]]) -> Result<(), Any> {
    let mut file = BufWriter::new(File::create(path)?);
    for part in parts {
        for v in *part {
            file.write_all(&v.to_le_bytes())?;
        }
    }
    Ok(file.flush()?)
}

fn load(path: &Path) -> Result<Vec<f32>, Any> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .read_to_end(&mut bytes)?;
    Ok(bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}

/// The pictures that make up the truth together.
fn truths(folder: &Path) -> Vec<PathBuf> {
    (0..)
        .map(|i| folder.join(format!("truth-{i}.f32")))
        .take_while(|path| path.exists())
        .collect()
}

fn read_truth(folder: &Path) -> Result<Vec<V>, Any> {
    let all = truths(folder);
    let mut sum = vec![[0.0; 3]; (WIDE * HIGH) as usize];
    for path in &all {
        let part = load(path)?;
        let pixels = sum.iter_mut().zip(part.as_chunks::<3>().0);
        pixels.for_each(|(s, c)| *s = film::add(*s, film::times(*c, 1.0 / all.len() as f32)));
    }
    if all.is_empty() {
        return Err(format!("no pictures in {}", folder.display()).into());
    }
    Ok(sum)
}

/// What the tracer sees with so many samples: thirteen numbers for each pixel, one kind after another.
fn look(
    tracer: &mut GpuPathTracer,
    stage: &Stage,
    size: (u32, u32),
    samples: u32,
) -> Result<Vec<f32>, Any> {
    let half = (samples / 2).max(1);
    let mut halves = Vec::new();
    for i in 0..samples / half {
        halves.push(trace(tracer, stage, size, i * half..(i + 1) * half, 7)?);
    }
    let hits = |k: usize| {
        halves[k]
            .normal_aov
            .as_ref()
            .map(|n| n.iter().map(|n| n[3]).collect::<Vec<_>>())
    };
    let weights: Vec<Vec<f32>> = (0..halves.len()).filter_map(hits).collect();
    let colors: Vec<Vec<V>> = halves
        .iter_mut()
        .map(|h| three(h.hdr_rgba32f.take()))
        .collect::<Result<_, _>>()?;
    let albedos: Vec<Vec<V>> = halves
        .iter_mut()
        .map(|h| three(h.albedo_aov.take()))
        .collect::<Result<_, _>>()?;
    let normals: Vec<Vec<V>> = halves
        .iter_mut()
        .map(|h| three(h.normal_aov.take()))
        .collect::<Result<_, _>>()?;
    let depths: Vec<Vec<f32>> = halves
        .iter_mut()
        .filter_map(|h| h.depth_aov.take())
        .collect();
    let n = halves.len();
    // Normals and depths count by how often something was hit.
    let middle = |all: &[Vec<V>], weighed: bool| -> Vec<V> {
        (0..all[0].len())
            .map(|p| {
                let w = |k: usize| if weighed { weights[k][p] } else { 1.0 };
                let sum = (0..n).fold([0.0; 3], |s, k| film::add(s, film::times(all[k][p], w(k))));
                film::times(sum, 1.0 / (0..n).map(w).sum::<f32>().max(1e-9))
            })
            .collect()
    };
    let depth: Vec<f32> = (0..depths[0].len())
        .map(|p| {
            let all: f32 = (0..n).map(|k| weights[k][p]).sum();
            (0..n).map(|k| depths[k][p] * weights[k][p]).sum::<f32>() / all.max(1e-9)
        })
        .collect();
    let normal: Vec<V> = middle(&normals, true).into_iter().map(film::unit).collect();
    Ok([
        colors[0].as_flattened(),
        colors[n - 1].as_flattened(),
        middle(&albedos, false).as_flattened(),
        normal.as_flattened(),
        &depth,
    ]
    .concat())
}

fn make(folder: &Path, names: &[&str]) -> Result<(), Any> {
    let mut tracer = GpuPathTracer::with_rt_backend(RayTracingBackend::Auto)?;
    for name in names {
        let Some(mut stage) = stage(name) else {
            println!("{name}: left out, its model is not on this computer");
            continue;
        };
        let to = folder.join(name);
        std::fs::create_dir_all(&to)?;
        let begun = Instant::now();
        tracer.upload_scene(&mut stage.shot.scene)?;
        tracer.set_hdri_env(stage.sky.as_ref())?;
        for samples in SAMPLES {
            if to.join(format!("{samples}.f32")).exists() {
                continue;
            }
            let seen = look(&mut tracer, &stage, (WIDE, HIGH), samples)?;
            save(&to.join(format!("{samples}.f32")), &[&seen])?;
        }
        // Other samples than those of the noisy pictures, and others each time.
        let part = truths(&to).len() as u32;
        let truth = trace(
            &mut tracer,
            &stage,
            (WIDE, HIGH),
            0..TRUTH,
            1_000_003 + part,
        )?;
        let rays = truth.total_rays;
        save(
            &to.join(format!("truth-{part}.f32")),
            &[three(truth.hdr_rgba32f)?.as_flattened()],
        )?;
        println!(
            "{name}: {} triangles, {:.0} s on {}, {rays} rays in the last step",
            stage.shot.scene.triangles.len(),
            begun.elapsed().as_secs_f64(),
            tracer.adapter_name(),
        );
    }
    Ok(())
}

// ---------- Judging them ----------

/// How far apart a screen would show two pictures, from 0 to 1.
fn apart(a: &[V], b: &[V]) -> f32 {
    let bright = brightness(a);
    let [a, b] = [a, b].map(|p| shown(p, bright));
    let both = a.as_flattened().iter().zip(b.as_flattened());
    both.map(|(a, b)| (a.sqrt() - b.sqrt()).abs()).sum::<f32>() / (3 * a.len()) as f32
}

/// Scenes to learn from: for each a file with what [`look`] gives for 1, 4, 16 and 64 samples and then the
/// truth, all as numbers of two bytes. The truth has as many samples as it takes until its two halves
/// agree well enough: what noise is left in it is as often too bright as too dark, so nobody learns it, and
/// more scenes teach more than cleaner ones. Where they never would, the scene is left out.
fn lessons(folder: &Path, numbers: std::ops::Range<u32>) -> Result<(), Any> {
    const SIZE: (u32, u32) = (512, 288);
    const TRUTH: u32 = 256;
    const ROUNDS: u32 = 6;
    const ENOUGH: f32 = 0.015;
    const MOST: f32 = 0.05;
    std::fs::create_dir_all(folder)?;
    // Whoever learns is told where a lens makes even colours and normals noisy, as in a film job.
    let blurred: Vec<u32> = Pool::shared()
        .each(numbers.len(), |i| {
            let number = numbers.start + i as u32;
            (lesson(number).shot.camera.aperture_radius > 0.0).then_some(number)
        })
        .into_iter()
        .flatten()
        .collect();
    let list: String = blurred.iter().map(|n| format!("{n:04}\n")).collect();
    std::fs::write(folder.join("lens.txt"), list)?;
    let mut tracer = GpuPathTracer::with_rt_backend(RayTracingBackend::Auto)?;
    for number in numbers {
        let to = folder.join(format!("{number:04}.f16"));
        if to.exists() {
            continue;
        }
        let begun = Instant::now();
        let mut stage = lesson(number);
        tracer.upload_scene(&mut stage.shot.scene)?;
        tracer.set_hdri_env(None)?;
        let mut halves = [(); 2].map(|()| vec![[0.0; 3]; (SIZE.0 * SIZE.1) as usize]);
        let mut off = f32::INFINITY;
        let mut rounds = 0;
        // Noise goes down with the root of the samples, so the first rounds tell what the last would say.
        while rounds == 0
            || (off > ENOUGH
                && rounds < ROUNDS
                && off * (rounds as f32 / ROUNDS as f32).sqrt() < MOST)
        {
            for (seed, half) in (0..).zip(&mut halves) {
                let seed = 1_000_003 + 2 * rounds + seed;
                let more = trace(&mut tracer, &stage, SIZE, 0..TRUTH, seed)?;
                let share = 1.0 / (rounds + 1) as f32;
                let more = three(more.hdr_rgba32f)?;
                let both = half.as_flattened_mut().iter_mut().zip(more.as_flattened());
                both.for_each(|(sum, v)| *sum += (v - *sum) * share);
            }
            rounds += 1;
            off = apart(&halves[0], &halves[1]);
        }
        if off > MOST {
            println!("{number}: left out, its halves are {off:.3} apart");
            std::fs::write(to, [])?;
            continue;
        }
        let mut all = Vec::new();
        for samples in SAMPLES {
            all.extend(look(&mut tracer, &stage, SIZE, samples)?);
        }
        let [first, second] = halves;
        let truth = first.as_flattened().iter().zip(second.as_flattened());
        all.extend(truth.map(|(a, b)| 0.5 * (a + b)));
        let bytes: Vec<u8> = all.iter().flat_map(|v| half(*v).to_le_bytes()).collect();
        // Under another name until it is whole, so that nobody learns from a part.
        let part = to.with_extension("part");
        std::fs::write(&part, bytes)?;
        std::fs::rename(part, &to)?;
        println!(
            "{number}: {} triangles, halves {off:.4} apart after {rounds} rounds, {:.1} s",
            stage.shot.scene.triangles.len(),
            begun.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

/// A number in two bytes, the nearest one.
fn half(v: f32) -> u16 {
    let sign = ((v.to_bits() >> 16) & 0x8000) as u16;
    let v = v.abs().min(65504.0);
    if v.is_nan() || v < 6.0e-8 {
        return sign;
    }
    // Below the smallest whole exponent steps are of one size.
    if v < 6.103_515_6e-5 {
        return sign | (v * 16_777_216.0).round() as u16;
    }
    sign | (((v.to_bits() + 0x0000_1000) >> 13) - (112 << 10)).min(0x7BFF) as u16
}

fn read_noisy(folder: &Path, samples: u32, sharp: bool) -> Result<Noisy, Any> {
    let path = folder.join(format!("{samples}.f32"));
    let all = load(&path)?;
    let pixels = (WIDE * HIGH) as usize;
    if all.len() != pixels * 13 {
        return Err(format!("{} is not a picture of {WIDE} by {HIGH}", path.display()).into());
    }
    let part = |k: usize| {
        all[k * pixels * 3..(k + 1) * pixels * 3]
            .as_chunks::<3>()
            .0
            .to_vec()
    };
    let halves: [Vec<V>; 2] = [part(0), part(1)];
    Ok(Noisy {
        samples,
        color: halves[0]
            .iter()
            .zip(&halves[1])
            .map(|(a, b)| film::times(film::add(*a, *b), 0.5))
            .collect(),
        halves,
        albedo: part(2),
        normal: part(3),
        depth: all[12 * pixels..].to_vec(),
        sharp,
    })
}

/// How a screen shows it, still in linear light: so bright that the middle of the truth is a medium
/// grey, through the same curve as our pictures of the path tracer.
fn shown(picture: &[V], bright: f32) -> Vec<V> {
    let curve = |x: f32| (x * (2.51 * x + 0.03) / (x * (2.43 * x + 0.59) + 0.14)).clamp(0.0, 1.0);
    picture
        .iter()
        .map(|c| c.map(|v| curve((v * bright).max(0.0))))
        .collect()
}

fn brightness(truth: &[V]) -> f32 {
    let mut all: Vec<f32> = truth
        .iter()
        .map(|c| film::dot(*c, [0.2126, 0.7152, 0.0722]))
        .collect();
    all.sort_by(f32::total_cmp);
    let logs: f64 = all.iter().map(|v| f64::from(v.max(1e-4)).ln()).sum();
    (0.2 / (logs / all.len() as f64).exp()) as f32
}

fn picture(shown: &[V], wide: u32) -> Result<Vec<u8>, Any> {
    let bytes = shown
        .iter()
        .flat_map(|c| c.map(|v| (mediaio::visual_eval::linear_to_srgb(v) * 255.0 + 0.5) as u8))
        .collect();
    let image = Image::new(
        wide,
        shown.len() as u32 / wide,
        3,
        SampleFormat::U8,
        ColorTag::Srgb,
        bytes,
    )?;
    Ok(encode_png(&image)?)
}

type Clean = Box<dyn Fn(&Noisy, u32) -> Result<Vec<V>, Any>>;

/// A way of cleaning.
struct Way {
    name: &'static str,
    clean: Clean,
}

fn with(cleaner: impl ImageDenoiser + 'static, name: &'static str) -> Way {
    let clean = move |noisy: &Noisy, wide: u32| {
        let beauty: Vec<f32> = noisy
            .color
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 1.0])
            .collect();
        let out = cleaner.denoise(&DenoiseInput {
            albedo: Some(AovBuffer::rgb32f(noisy.albedo.as_flattened())),
            normal: Some(AovBuffer::rgb32f(noisy.normal.as_flattened())),
            ..DenoiseInput::beauty_only(wide, noisy.color.len() as u32 / wide, &beauty)
        })?;
        Ok(out
            .rgba32f
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| [c[0], c[1], c[2]])
            .collect())
    };
    Way {
        name,
        clean: Box::new(clean),
    }
}

fn intels(clean_aux: bool) -> Result<OidnDenoiser, Any> {
    Ok(OidnDenoiser::discover(OidnConfig {
        device: OidnDevicePreference::Cpu,
        clean_aux,
        ..OidnConfig::default()
    })?)
}

fn ways() -> Result<Vec<Way>, Any> {
    let mut all = vec![
        Way {
            name: "noisy",
            clean: Box::new(|noisy, _| Ok(noisy.color.clone())),
        },
        with(JointATrousDenoiser::default(), "atrous"),
        with(intels(true)?, "intel-as-used"),
        with(intels(false)?, "intel"),
    ];
    // Our own net on the processor and on the graphics card, with other weights if they are named.
    let net: &'static Net = match std::env::var_os("FORGE_FILM_NET") {
        Some(weights) => Box::leak(Box::new(Net::read(&std::fs::read(weights)?)?)),
        None => Net::ours(),
    };
    let card = CleanNet::new(gpu::shared_context()?, net)?;
    all.push(Way {
        name: "net",
        clean: Box::new(move |noisy, wide| {
            Ok(net.clean(&noisy.seen(wide), noisy.samples, &Pool::shared())?)
        }),
    });
    all.push(Way {
        name: "net-on-card",
        clean: Box::new(move |noisy, wide| {
            Ok(card.clean(&noisy.seen(wide), noisy.samples, &Pool::shared())?)
        }),
    });
    Ok(all)
}

fn judge(folder: &Path, names: &[&str]) -> Result<(), Any> {
    let mut ways = ways()?;
    if let Ok(wanted) = std::env::var("FORGE_FILM_WAYS") {
        ways.retain(|way| wanted.split(',').any(|name| name == way.name));
    }
    println!(
        "{:22} {:>14} {:>8} {:>8} {:>8}",
        "", "", "FLIP", "SSIM", "off by"
    );
    let mut sums = vec![[0.0_f64; 3]; ways.len() * SAMPLES.len()];
    let mut scenes = 0.0;
    for name in names {
        let from = folder.join(name);
        let Ok(truth) = read_truth(&from) else {
            println!("{name}: no pictures");
            continue;
        };
        scenes += 1.0;
        let bright = brightness(&truth);
        let seen = shown(&truth, bright);
        std::fs::write(from.join("truth.png"), picture(&seen, WIDE)?)?;
        let as_image = |p: &[V]| EvalImage {
            width: WIDE,
            height: HIGH,
            rgba: p.iter().map(|c| [c[0], c[1], c[2], 1.0]).collect(),
            is_linear: true,
        };
        let true_image = as_image(&seen);
        let sharp = stage(name).is_none_or(|s| s.shot.camera.aperture_radius == 0.0);
        let mut results = Vec::new();
        for samples in SAMPLES {
            let noisy = read_noisy(&from, samples, sharp)?;
            for way in &ways {
                results.push((samples, way.name, (way.clean)(&noisy, WIDE)?));
            }
        }
        let numbers = Pool::shared().each(results.len(), |i| {
            let (samples, way, cleaned) = &results[i];
            let shown = shown(cleaned, bright);
            let flip = judge::mean(&judge::flip(&seen, &shown, WIDE as usize));
            let ssim = evaluate(&true_image, &as_image(&shown)).map_or(f64::NAN, |m| m.ssim);
            let off = judge::off_by(&truth, cleaned, 0.01 / bright);
            let png = picture(&shown, WIDE).map_err(|e| e.to_string());
            let written = png.and_then(|png| {
                let to = from.join(format!("{samples}-{way}.png"));
                std::fs::write(to, png).map_err(|e| e.to_string())
            });
            (written, [flip, ssim, off])
        });
        for (i, ((samples, way, _), (written, now))) in results.iter().zip(numbers).enumerate() {
            written?;
            println!(
                "{name:10} {samples:>3} samples {way:>14} {:8.4} {:8.4} {:8.4}",
                now[0], now[1], now[2]
            );
            sums[i].iter_mut().zip(now).for_each(|(s, n)| *s += n);
        }
    }
    for (i, sum) in sums.iter().enumerate() {
        let (samples, way) = (SAMPLES[i / ways.len()], ways[i % ways.len()].name);
        let [flip, ssim, off] = sum.map(|s| s / f64::max(scenes, 1.0));
        println!(
            "{:10} {samples:>3} samples {way:>14} {flip:8.4} {ssim:8.4} {off:8.4}",
            "all"
        );
    }
    Ok(())
}

// ---------- Time and memory ----------

/// The most memory that this program ever had, in megabytes.
fn most_memory() -> f64 {
    let all = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = all.lines().find_map(|l| l.strip_prefix("VmHWM:"));
    line.and_then(|l| l.trim().trim_end_matches(" kB").parse::<f64>().ok())
        .unwrap_or(f64::NAN)
        / 1024.0
}

/// One way for each run, so that the memory is its own.
fn time(folder: &Path, wanted: &str) -> Result<(), Any> {
    let small = read_noisy(&folder.join("room"), 4, true)?;
    let (wide, high) = (1920_usize, 1080_usize);
    let larger = |p: &[V]| -> Vec<V> {
        (0..wide * high)
            .map(|i| p[i / wide / 2 * WIDE as usize + i % wide / 2])
            .collect()
    };
    let noisy = Noisy {
        samples: small.samples,
        halves: small.halves.each_ref().map(|h| larger(h)),
        color: larger(&small.color),
        albedo: larger(&small.albedo),
        normal: larger(&small.normal),
        depth: (0..wide * high)
            .map(|i| small.depth[i / wide / 2 * WIDE as usize + i % wide / 2])
            .collect(),
        sharp: small.sharp,
    };
    let before = most_memory();
    let ways = ways()?;
    let way = ways
        .iter()
        .find(|w| w.name == wanted)
        .ok_or("no such way")?;
    let mut times: Vec<f64> = Vec::new();
    for _ in 0..7 {
        let begun = Instant::now();
        std::hint::black_box((way.clean)(&noisy, wide as u32)?);
        times.push(begun.elapsed().as_secs_f64() * 1e3);
    }
    let first = times[0];
    times.sort_by(f64::total_cmp);
    println!(
        "{wanted:>14}: first {first:.0} ms, best {:.0}, middle {:.0}; {:.0} MB more",
        times[0],
        times[3],
        most_memory() - before
    );
    Ok(())
}

fn compare(a: &str, b: &str) -> Result<(), Any> {
    let read = |path: &str| -> Result<(usize, Vec<V>), Any> {
        let image = decode_png(&std::fs::read(path)?, &DecodeLimits::standard_4k())?;
        let linear = |v: u8| mediaio::visual_eval::srgb_to_linear(f32::from(v) / 255.0);
        let step = usize::from(image.channels);
        let pixels = image
            .data
            .chunks_exact(step)
            .map(|p| [0, 1, 2].map(|c| linear(p[c.min(step - 1)])));
        Ok((image.width as usize, pixels.collect()))
    };
    let ((wide, a), (_, b)) = (read(a)?, read(b)?);
    println!("FLIP {:.6}", judge::mean(&judge::flip(&a, &b, wide)));
    Ok(())
}

fn main() -> Result<(), Any> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let folder = PathBuf::from(words.get(1).copied().unwrap_or("."));
    let named = |from: usize| {
        if words.len() > from {
            words[from..].to_vec()
        } else {
            NAMES.to_vec()
        }
    };
    match words.as_slice() {
        ["make", _, ..] => make(&folder, &named(2)),
        ["lessons", _, from, to] => lessons(&folder, from.parse()?..to.parse()?),
        ["judge", _, ..] => judge(&folder, &named(2)),
        ["time", _, way] => time(&folder, way),
        ["compare", a, b] => compare(a, b),
        _ => Err("cleaning make|judge FOLDER [SCENE…], lessons FOLDER FROM TO, time FOLDER WAY, or compare A B".into()),
    }
}
