//! Makes a GLB file of an FBX or OBJ: `cargo run --release -p model-import --example convert FROM TO [largest picture]`.
use std::path::Path;
use std::process::ExitCode;

use model_import::{Options, convert};

fn main() -> ExitCode {
    let given: Vec<String> = std::env::args().skip(1).collect();
    let [from, to, rest @ ..] = given.as_slice() else {
        eprintln!("convert FROM TO [largest side of a picture]");
        return ExitCode::FAILURE;
    };
    let mut options = Options::default();
    if let Some(side) = rest.first().and_then(|it| it.parse().ok()) {
        options.picture_side = side;
    }
    let done = convert(Path::new(from), &options).and_then(|made| {
        std::fs::write(to, &made.glb).map_err(|error| error.to_string())?;
        Ok(made)
    });
    match done {
        Ok(made) => {
            println!(
                "{to}: {} triangles, {} joints, {} materials, {:.1} MB, movements {:?}",
                made.triangles,
                made.joints,
                made.materials,
                made.glb.len() as f64 / 1e6,
                made.movements
            );
            made.notes.iter().for_each(|note| println!("  {note}"));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{from}: {error}");
            ExitCode::FAILURE
        }
    }
}
