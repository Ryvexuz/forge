//! What stays in memory of the files of a level.

use std::fs;

use game_runtime::world::Project;

use crate::support::{Folder, cube, glb};

/// A cube whose material has the picture at `uri`.
fn painted(uri: &str) -> Vec<u8> {
    let plain = cube(6);
    let word = |at: usize| u32::from_le_bytes(plain[at..at + 4].try_into().unwrap()) as usize;
    let json = std::str::from_utf8(&plain[20..20 + word(12)]).unwrap();
    let json = json.replace("\"indices\":4", "\"indices\":4,\"material\":0");
    let look = format!(
        r#"{{"images":[{{"uri":"{uri}"}}],"textures":[{{"source":0}}],
        "materials":[{{"pbrMetallicRoughness":{{"baseColorTexture":{{"index":0}}}}}}],"#
    );
    glb(&json.replacen('{', &look, 1), &plain[28 + word(12)..])
}

/// A level with two things that have the same picture, and the picture for itself.
fn wall(name: &str) -> (Folder, Vec<u8>) {
    let folder = Folder::new(name);
    let red = [200, 30, 30, 255].repeat(16);
    let picture = mediaio::png::export_rgba_png_bytes(4, 4, &red).unwrap();
    folder.write("textures/wall.png", &picture);
    folder.write("models/brick.glb", &painted("../textures/wall.png"));
    let mut other = painted("../textures/wall.png");
    let place = other.len() - 2;
    other[place..].copy_from_slice(&0_u16.to_le_bytes());
    folder.write("models/stone.glb", &other);
    let assets = [
        ("wall", "textures/wall.png"),
        ("brick", "models/brick.glb"),
        ("stone", "models/stone.glb"),
    ];
    let body = "entity 1 \"Brick\"\n  model brick\nentity 2 \"Stone\"\n  model stone\n";
    folder.level("yard", &assets, body);
    (folder, picture)
}

#[test]
fn many_models_share_a_picture_that_stays_on_the_disk() {
    let (folder, picture) = wall("shared-picture");
    let project = Project::open(&folder.0.join("levels/yard.bslevel")).unwrap();
    let level = project.load("yard").unwrap();
    let of = |name: &str| &level.models[name].document.images[0].data;
    assert!(of("brick").is(of("stone")));
    assert!(of("brick").is(&level.textures["wall"]));
    assert_eq!(of("brick").held(), 0, "the bytes are only read when needed");
    assert_eq!(*of("brick").read().unwrap(), picture);
}

#[test]
fn a_picture_that_changes_while_a_game_runs_is_not_mixed_up() {
    let (folder, _) = wall("changed-picture");
    let path = folder.0.join("levels/yard.bslevel");
    let level = Project::open(&path).unwrap().load("yard").unwrap();
    let before = level.models["brick"].document.images[0].data.clone();
    let blue = [30, 30, 200, 255].repeat(16);
    let other = mediaio::png::export_rgba_png_bytes(4, 4, &blue).unwrap();
    // Editors write a new file and put it in the place of the old one.
    folder.write("textures/new.png", &other);
    let place = |name: &str| folder.0.join("textures").join(name);
    fs::rename(place("new.png"), place("wall.png")).unwrap();
    let error = before.read().unwrap_err().to_string();
    assert!(error.contains("changed"), "{error}");
}
