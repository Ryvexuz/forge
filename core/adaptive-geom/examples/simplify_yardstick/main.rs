//! How good simpler versions of models are, seen from outside: what they are off from the model at the same number of
//! triangles, what somebody sees of that where they would be shown, how long making them takes and how much memory.
//!
//! `simplify_yardstick quality [case…] [method=N…] [out=FOLDER]`: with a folder it writes pictures side by side. With
//! methods only those next to what the renderer has today.
//! A case is one of ours or a file among the examples of the games, such as `wood/models/oak.glb`.
//! `simplify_yardstick time [case…] [method=N…]`: what the renderer asks for when it loads the model. `FORGE_THREADS=1` for one thread.
//! `simplify_yardstick memory [case…]`: the most that is held on top of the model, each in a program of its own.
//!
//! `simplify_yardstick rest [case…]`: the order of triangles, small pieces and fewer triangles without all that a model has.
//!
//! `simplify_yardstick walk [case…]`: how much changes at once while somebody walks towards the model.
//!
//! `simplify_yardstick check`: whether the yardstick itself is right, on surfaces for which the answer is known.
//!
//! All versions of a model with one share of its triangles are drawn at one size: that at which the renderer shows the
//! one that it makes today, when that says that it strays by one pixel. Where today's has less than half of the
//! triangles that it may have, or more than those, that says nothing, and it is two pixels for the root of the number.
mod measure;
mod methods;
mod models;
mod picture;
mod rest;
mod theirs;
mod walk;

use measure::{Off, Tree, off, places, tips};
use methods::{Maker, Method, Version, lengths};
use models::{ALL, Shape, Vertex, load};
use picture::{Picture, Seen, VIEWS, compare, draw};
use std::error::Error;
use std::time::Instant;

/// Percent of the triangles that a version may have.
const SHARES: [usize; 4] = [50, 25, 10, 3];
/// How many places are measured on each surface.
const PLACES: usize = 40_000;

fn main() -> Result<(), Box<dyn Error>> {
    let mut what = "quality".to_owned();
    let mut out = None;
    let mut cases = Vec::new();
    let mut only: Vec<usize> = Vec::new();
    for word in std::env::args().skip(1) {
        if let Some(folder) = word.strip_prefix("out=") {
            std::fs::create_dir_all(folder)?;
            out = Some(folder.to_owned());
        } else if let Some(method) = word.strip_prefix("method=") {
            only.push(method.parse()?);
        } else if ALL.contains(&word.as_str()) || word.ends_with(".glb") || word.ends_with(".gltf")
        {
            cases.push(word);
        } else {
            what = word;
        }
    }
    if cases.is_empty() {
        cases = ALL.map(str::to_owned).to_vec();
    }
    match what.as_str() {
        "quality" => {
            println!(
                "Lengths in 1/1000 of the radius. from: from places on the model to the version, to: the other way.\n"
            );
            for case in &cases {
                quality(&load(case)?, &only, out.as_deref())?;
            }
        }
        "time" => {
            println!(
                "| case | triangles | what | best ms | middle ms | best work, ms | middle work | ns for each triangle made |\n|---|--:|---|--:|--:|--:|--:|--:|"
            );
            for case in &cases {
                time(&load(case)?, &only);
            }
        }
        "memory" => {
            println!("| case | what | MB |\n|---|---|--:|");
            for case in &cases {
                let shape = load(case)?;
                for (i, method) in Method::ALL
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| m.suits(&shape))
                {
                    let own = std::process::Command::new(std::env::current_exe()?)
                        .args(["held", case, &format!("method={i}")])
                        .output()?;
                    let held = String::from_utf8(own.stdout)?;
                    println!("| {case} | {} | {} |", method.name(), held.trim());
                }
            }
        }
        "rest" => {
            println!("case|what|our ms|their ms|ours|theirs");
            for case in &cases {
                rest::compare(&load(case)?);
            }
        }
        "walk" => {
            println!(
                "For each the greatest change below 64 pixels, from there on, and all of those."
            );
            println!("case|what|changes|triangles|colour|||outline|||structure||");
            for case in &cases {
                walk::compare_all(&load(case)?);
            }
        }
        "check" => check()?,
        "held" => held(
            &load(&cases[0])?,
            Method::ALL[*only.first().ok_or("which method?")?],
        )?,
        _ => return Err(format!("quality, time or memory, not {what}").into()),
    }
    Ok(())
}

struct Judged {
    share: usize,
    method: Method,
    version: Version,
    size: usize,
    from: Off,
    to: Off,
    posed: Option<f32>,
    seen: Seen,
}

fn vertices<'a>(shape: &'a Shape, version: &'a Version) -> &'a [Vertex] {
    version.vertices.as_deref().unwrap_or(&shape.vertices)
}

fn quality(shape: &Shape, only: &[usize], out: Option<&str>) -> Result<(), Box<dyn Error>> {
    let count = shape.indices.len() / 3;
    let mut methods: Vec<Method> = Method::ALL.into_iter().filter(|m| m.suits(shape)).collect();
    // The first is what the renderer has today, which says how large the pictures are.
    if !only.is_empty() {
        let first = methods[0];
        let asked = |m: &Method| only.iter().any(|i| Method::ALL.get(*i) == Some(m));
        methods.retain(|m| *m == first || asked(m));
    }
    let makers = threads::each(methods.len(), |i| Maker::new(methods[i], shape));
    let made = threads::each(methods.len() * SHARES.len(), |i| {
        makers[i % methods.len()].version(count * SHARES[i / methods.len()] / 100)
    });
    let length = lengths(shape);
    let own = places(&shape.vertices, &shape.indices, PLACES);
    let own_tips = tips(&shape.vertices, &shape.indices);
    let tree = Tree::new(&shape.vertices, &shape.indices);
    let bent = (!shape.pose.is_empty()).then(|| shape.posed(&shape.vertices));
    // What the renderer uses today says how large the pictures are.
    let sizes: Vec<usize> = (0..SHARES.len())
        .map(|s| {
            let (today, may) = (&made[s * methods.len()], count * SHARES[s] / 100);
            let fair = (may / 2..=may).contains(&(today.indices.len() / 3));
            let size = if fair {
                2.0 / today.says
            } else {
                2.0 * (may as f32).sqrt()
            };
            size.clamp(32.0, 768.0) as usize
        })
        .collect();
    let views = threads::each(SHARES.len() * VIEWS.len(), |i| {
        let size = sizes[i / VIEWS.len()];
        draw(
            shape,
            &shape.vertices,
            &shape.indices,
            VIEWS[i % VIEWS.len()],
            size,
        )
    });
    let mut all: Vec<Judged> = Vec::new();
    for (i, version) in made.into_iter().enumerate() {
        let share = i / methods.len();
        let vertices = vertices(shape, &version);
        let there = Tree::new(vertices, &version.indices);
        let from = off(&own, &own_tips, &there, &length);
        let made = places(vertices, &version.indices, PLACES);
        let to = off(&made, &tips(vertices, &version.indices), &tree, &length);
        let posed = bent.as_ref().map(|bent| {
            let posed = shape.posed(vertices);
            let one = off(
                &places(bent, &shape.indices, PLACES),
                &[],
                &Tree::new(&posed, &version.indices),
                &length,
            );
            let two = off(
                &places(&posed, &version.indices, PLACES),
                &[],
                &Tree::new(bent, &shape.indices),
                &length,
            );
            one.mean.max(two.mean)
        });
        let seen = threads::each(VIEWS.len(), |v| {
            let other = draw(shape, vertices, &version.indices, VIEWS[v], sizes[share]);
            compare(&views[share * VIEWS.len() + v], &other)
        });
        all.push(Judged {
            share: SHARES[share],
            method: methods[i % methods.len()],
            size: sizes[share],
            from,
            to,
            posed,
            seen: Seen::mean(&seen),
            version,
        });
    }
    println!(
        "### {}, {count} triangles, {} vertices\n",
        shape.name,
        shape.vertices.len()
    );
    println!(
        "| % | made by | triangles | most from | most to | mean from | mean to | normals ° | painted | posed | says | px | colour | outline % | structure % | covers % |"
    );
    println!("|--:|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|--:|");
    for j in &all {
        println!(
            "| {} | {} | {} | {:.2} | {:.2} | {:.3} | {:.3} | {:.2} | {:.2} | {} | {:.2} | {} | {:.2} | {:.2} | {:.2} | {:+.2} |",
            j.share,
            j.method.name(),
            j.version.indices.len() / 3,
            j.from.most,
            j.to.most,
            j.from.mean,
            j.to.mean,
            0.5 * (j.from.turned + j.to.turned),
            0.5 * (j.from.slid + j.to.slid),
            j.posed.map_or("-".into(), |p| format!("{p:.3}")),
            j.version.says * 1e3,
            j.size,
            j.seen.color,
            j.seen.outline,
            j.seen.structure,
            j.seen.covers,
        );
    }
    println!();
    if let Some(folder) = out {
        sheet(shape, &all, methods.len(), folder)?;
    }
    Ok(())
}

/// The model and all of its versions from close by, and in the corner as large as they are shown: one row for each share.
fn sheet(
    shape: &Shape,
    all: &[Judged],
    methods: usize,
    folder: &str,
) -> Result<(), Box<dyn Error>> {
    const WIDE: usize = 400;
    let cells = methods + 1;
    let mut image = image::RgbImage::new((cells * WIDE) as u32, (SHARES.len() * WIDE) as u32);
    let drawn = threads::each(SHARES.len() * cells * 2, |i| {
        let (row, cell) = (i / 2 / cells, i / 2 % cells);
        let first = row * methods;
        let size = if i % 2 == 0 {
            WIDE
        } else {
            all[first].size.min(WIDE / 3)
        };
        let (vertices, indices) = match cell.checked_sub(1) {
            None => (&shape.vertices[..], &shape.indices),
            Some(m) => {
                let version = &all[first + m].version;
                (vertices(shape, version), &version.indices)
            }
        };
        draw(shape, vertices, indices, VIEWS[0], size)
    });
    for (i, picture) in drawn.iter().enumerate() {
        let aside = if i % 2 == 0 { 0 } else { WIDE - picture.size };
        put(
            &mut image,
            picture,
            (i / 2 % cells * WIDE + aside, i / 2 / cells * WIDE + aside),
        );
    }
    image.save(format!("{folder}/{}.png", shape.name))?;
    outlines(shape, all, methods, folder)
}

/// What each version covers from two sides: red where only the model does, blue where only the version does.
fn outlines(
    shape: &Shape,
    all: &[Judged],
    methods: usize,
    folder: &str,
) -> Result<(), Box<dyn Error>> {
    const WIDE: usize = 640;
    const SIDES: usize = 2;
    let own = threads::each(SIDES, |v| {
        draw(shape, &shape.vertices, &shape.indices, VIEWS[v], WIDE)
    });
    let cells = methods * SIDES;
    let mut image = image::RgbImage::new((cells * WIDE) as u32, (SHARES.len() * WIDE) as u32);
    let drawn = threads::each(all.len() * SIDES, |i| {
        let version = &all[i / SIDES].version;
        let vertices = vertices(shape, version);
        draw(shape, vertices, &version.indices, VIEWS[i % SIDES], WIDE)
    });
    for (i, picture) in drawn.iter().enumerate() {
        for (at, there) in picture.pixels.iter().enumerate() {
            let (was, is) = (own[i % SIDES].pixels[at][3], there[3]);
            let both = 0.45 * was.min(is);
            let light = [both + (was - is).max(0.0), both, both + (is - was).max(0.0)];
            image.put_pixel(
                (i % cells * WIDE + at % WIDE) as u32,
                (i / cells * WIDE + at / WIDE) as u32,
                image::Rgb(light.map(|v| (v * 255.0) as u8)),
            );
        }
    }
    image.save(format!("{folder}/{}-outline.png", shape.name))?;
    Ok(())
}

/// A model with one skin, because where two lie in one place nobody can say what is painted there. Against itself it is
/// off by nothing. All of it moved a little is off by no more than that, and by just that
/// where it was moved out of a plane. With a hole in it, only the way from the model to it finds that.
fn check() -> Result<(), Box<dyn Error>> {
    let shape = load("trunk")?;
    let length = lengths(&shape);
    let measured = |a: &[Vertex], i: &[u32], b: &[Vertex], j: &[u32]| {
        off(
            &places(a, i, PLACES),
            &tips(a, i),
            &Tree::new(b, j),
            &length,
        )
    };
    let (own, all) = (&shape.vertices, &shape.indices);
    let same = measured(own, all, own, all);
    let picture = draw(&shape, own, all, VIEWS[0], 300);
    let alike = compare(&picture, &draw(&shape, own, all, VIEWS[0], 300));
    println!("itself: {same:?} {alike:?}");
    if same.most > 0.01
        || same.turned > 0.5
        || same.slid > 0.1
        || alike.color != 0.0
        || alike.structure.abs() > 1e-3
    {
        return Err("the model is off from itself".into());
    }
    let moved: Vec<Vertex> = own
        .iter()
        .map(|v| Vertex {
            at: [v.at[0] + 0.003, v.at[1], v.at[2]],
            ..*v
        })
        .collect();
    let near = measured(own, all, &moved, all);
    println!("moved by 3: {near:?}");
    if !(2.9..3.001).contains(&near.most) || near.mean > 3.0 {
        return Err("a model that was moved is not off by as much".into());
    }
    let hole: Vec<u32> = (all.as_chunks::<3>().0.iter())
        .filter(|t| own[t[0] as usize].at[0] < 0.2)
        .flatten()
        .copied()
        .collect();
    let (from, to) = (
        measured(own, all, own, &hole),
        measured(own, &hole, own, all),
    );
    println!("with a part missing: {from:?} {to:?}");
    if from.most < 100.0 || to.most > 0.01 {
        return Err("a missing part was not found".into());
    }
    Ok(())
}

fn put(image: &mut image::RgbImage, picture: &Picture, at: (usize, usize)) {
    for (i, light) in picture.shown().enumerate() {
        let (x, y) = (at.0 + i % picture.size, at.1 + i / picture.size);
        image.put_pixel(
            x as u32,
            y as u32,
            image::Rgb(light.map(|v| (v * 255.0) as u8)),
        );
    }
}

/// How long all threads together have been on a processor, in milliseconds, where the system tells. It says more than the time
/// that has passed while the computer does other things.
fn worked() -> f64 {
    let Ok(all) = std::fs::read_dir("/proc/self/task") else {
        return 0.0;
    };
    let one = |thread: std::io::Result<std::fs::DirEntry>| -> Option<f64> {
        let says = std::fs::read_to_string(thread.ok()?.path().join("schedstat")).ok()?;
        says.split(' ').next()?.parse().ok()
    };
    all.filter_map(one).sum::<f64>() / 1e6
}

/// How long each method takes: all of them in turns, at least five times, so that whatever else the computer does meets
/// all of them. The work is that of all threads, also for each triangle in what it made, as some go further than others.
fn time(shape: &Shape, only: &[usize]) {
    type Work<'a> = Box<dyn Fn() -> usize + 'a>;
    let mut all: Vec<(String, Work, [Vec<f64>; 2], usize)> = Vec::new();
    for (i, method) in Method::ALL.into_iter().enumerate() {
        if !method.suits(shape) || !only.is_empty() && !only.contains(&i) {
            continue;
        }
        let name = method.name().to_owned();
        let mut add = |name, work| all.push((name, work, Default::default(), 0));
        if let Method::Ours | Method::OursMoved = method {
            let nine = move || methods::ours_nine(shape, method == Method::OursMoved) / 3;
            add(format!("{name}, nine versions"), Box::new(nine));
        }
        add(name, Box::new(move || work(shape, method)));
    }
    let begin = Instant::now();
    for round in 0..15 {
        if round >= 5 && begin.elapsed().as_secs_f32() > 5.0 {
            break;
        }
        for (_, work, [took, on], made) in &mut all {
            let (start, before) = (Instant::now(), worked());
            *made = std::hint::black_box(work());
            took.push(start.elapsed().as_secs_f64() * 1e3);
            on.push(worked() - before);
        }
    }
    let count = shape.indices.len() / 3;
    for (what, _, took, made) in all {
        let [[best, middle], [least, usual]] = took.map(|mut all| {
            all.sort_by(f64::total_cmp);
            [all[0], all[all.len() / 2]]
        });
        println!(
            "| {} | {count} | {what} | {best:.1} | {middle:.1} | {least:.1} | {usual:.1} | {:.0} |",
            shape.name,
            least * 1e6 / made.max(1) as f64
        );
    }
}

/// What is asked for when a model is loaded: nine versions that stray further and further, or all pieces. Of what is
/// made for a number of triangles, one version with a tenth. Says how many triangles there are in all of it.
fn work(shape: &Shape, method: Method) -> usize {
    match method {
        Method::Versions => {
            let Maker::Versions(parts) = Maker::new(method, shape) else {
                return 0;
            };
            methods::nine(&parts) / 3
        }
        Method::Pieces | Method::OursPieces | Method::OursPiecesMoved => {
            match Maker::new(method, shape) {
                Maker::Pieces(_, made) | Maker::Trees(_, made, _) => {
                    made.iter().map(|p| p.indices.len() / 3).sum()
                }
                _ => 0,
            }
        }
        Method::Whole | Method::Moved | Method::Ours | Method::OursMoved => {
            Maker::new(method, shape)
                .version(shape.indices.len() / 30)
                .indices
                .len()
                / 3
        }
    }
}

/// The most memory that this program has held since it was last asked to forget it, in kB.
fn most_held() -> Result<f64, Box<dyn Error>> {
    let status = std::fs::read_to_string("/proc/self/status")?;
    let line = status
        .lines()
        .find(|l| l.starts_with("VmHWM"))
        .ok_or("no VmHWM")?;
    Ok(line.split_whitespace().nth(1).ok_or("no number")?.parse()?)
}

fn held(shape: &Shape, method: Method) -> Result<(), Box<dyn Error>> {
    std::fs::write("/proc/self/clear_refs", "5")?;
    let before = most_held()?;
    std::hint::black_box(work(shape, method));
    println!("{:.0}", (most_held()? - before) / 1024.0);
    Ok(())
}
