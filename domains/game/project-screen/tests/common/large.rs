//! A project with as many files as anyone has, for a test and for the measurements.

use std::fs;
use std::path::Path;

use mediaio::png::{PngColorType, encode_png_raw};

/// Files in one folder. The first folder has a tenth of all files.
const FOLDER: usize = 200;

pub fn path(i: usize, count: usize) -> String {
    let names = ["oak", "pine", "Old_Chair", "wall", "floor", "rock"];
    let kind = if i % 4 == 3 { "gltf" } else { "png" };
    let name = names[i % names.len()];
    if i < count / 10 {
        return format!("everything/{name}_{i}.{kind}");
    }
    format!("folder_{}/set_{}/{name}_{i}.{kind}", i / 20_000, i / FOLDER)
}

/// Real pictures, each of its own colour, and models that use them.
pub fn write(root: &Path, count: usize) {
    for i in 0..count {
        let path = path(i, count);
        let full = root.join(&path);
        if i == 0 || i % FOLDER == 0 || i == count / 10 {
            fs::create_dir_all(full.parent().unwrap()).unwrap();
        }
        if i % 4 == 3 {
            let up = "../".repeat(path.matches('/').count());
            let used = self::path(i - 2, count);
            let text =
                format!(r#"{{"asset":{{"version":"2.0"}},"images":[{{"uri":"{up}{used}"}}]}}"#);
            fs::write(full, text).unwrap();
        } else {
            let color = [
                (i % 256) as u8,
                (i / 256 % 256) as u8,
                (i / 65_536 * 100) as u8,
            ];
            let pixels: Vec<u8> = (0..32 * 32)
                .flat_map(|at| if at % 32 < 16 { color } else { [200, 200, 200] })
                .collect();
            let png = encode_png_raw(32, 32, 8, &PngColorType::Rgb, &pixels).unwrap();
            fs::write(full, png).unwrap();
        }
    }
}
