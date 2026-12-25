//! Times the catalogue on a made-up project: `catalog_bench <empty folder> [files]`.
//!
//! Writes the files, so use a folder on the disk you want to know about. Delete it afterwards.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use asset_db::catalog::{Catalog, Query, Sort};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let root = args.next().ok_or("name a folder to write to")?;
    let count: usize = args.next().map_or(Ok(100_000), |n| n.parse())?;
    let root = Path::new(&root);
    fs::create_dir_all(root)?;
    if fs::read_dir(root)?.next().is_none() {
        write_project(root, count)?;
    }

    let start = Instant::now();
    let mut catalog = Catalog::open(root, vec![])?;
    println!(
        "open: {:.1} ms, {} files known",
        ms(start),
        catalog.entries().len()
    );
    let start = Instant::now();
    let found = catalog.scan().run()?;
    println!("scan: {:.1} ms, {} files read", ms(start), found.read);
    let start = Instant::now();
    catalog.apply(found)?;
    println!(
        "apply: {:.1} ms, {} files",
        ms(start),
        catalog.entries().len()
    );

    for text in [
        "",
        "o",
        "oak_5",
        "oak chair -old",
        "kind:texture width>=16 in:folder_7",
        "(oak or pine) size<1kb",
        "uses:oak_50",
        "is:unused",
        "is:missing",
    ] {
        for sort in [Sort::Best, Sort::Name, Sort::Size] {
            let mut times: Vec<f64> = Vec::new();
            let mut found = Vec::new();
            for _ in 0..21 {
                let start = Instant::now();
                let query: Query = text.parse()?;
                found = catalog.search(&query, &sort, 0);
                times.push(ms(start));
            }
            times.sort_by(f64::total_cmp);
            println!(
                "search `{text}` by {sort:?}: middle {:.2} ms, worst {:.2} ms, {} found",
                times[10],
                times[20],
                found.len()
            );
        }
    }
    let texture = catalog
        .entries()
        .iter()
        .find(|e| !catalog.used_by(&e.path).is_empty())
        .map(Arc::clone)
        .ok_or("nothing is used")?;
    let start = Instant::now();
    let to = format!("moved/{}", texture.name());
    let plan = catalog.plan_move(&[(&texture.path, &to)])?;
    println!(
        "plan a move: {:.1} ms, {} to update",
        ms(start),
        plan.updated().count()
    );
    let start = Instant::now();
    let undo = catalog.carry_out(plan)?;
    println!("move: {:.1} ms", ms(start));
    catalog.carry_out(undo)?;
    Ok(())
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// Three textures to every model, 200 files to a folder.
fn write_project(root: &Path, count: usize) -> std::io::Result<()> {
    let names = ["oak", "pine", "Old_Chair", "wall", "floor", "rock"];
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(1024_u32.to_be_bytes());
    png.extend(512_u32.to_be_bytes());
    png.extend([8, 6, 0, 0, 0]);
    let path = |i: usize| {
        let kind = if i % 4 == 3 { "gltf" } else { "png" };
        format!(
            "folder_{}/set_{}/{}_{i}.{kind}",
            i / 20_000,
            i / 200,
            names[i % names.len()]
        )
    };
    for i in 0..count {
        let full = root.join(path(i));
        if i % 200 == 0 {
            fs::create_dir_all(full.parent().unwrap_or(root))?;
        }
        if i % 4 == 3 {
            // The texture three before it is used by nothing, and every 1000th one is missing.
            let other = if i % 1000 == 3 {
                "none".to_owned()
            } else {
                path(i - 1)
            };
            fs::write(
                full,
                format!(
                    r#"{{"asset":{{"version":"2.0"}},"images":[{{"uri":"../../{}"}},{{"uri":"../../{other}"}}]}}"#,
                    path(i - 2)
                ),
            )?;
        } else {
            fs::write(full, &png)?;
        }
    }
    Ok(())
}
