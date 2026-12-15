use std::path::Path;

use procedural_geometry::asset::{ProceduralAsset, build_default_building_asset};
use procedural_geometry::config::ProceduralConfig;
use scene::format::SceneFile;
use scene::hierarchy::Node;
use scene::layer::Layer;
use scene::math::Vec3;
use scene::transform::Transform;
use sculpt::brush::SculptDab;
use sculpt::config::{SculptConfig, find_broadsword_scratch_dir, write_scratch_artifact};
use sculpt::model_scene::{Edit, ModelError, ModelScene};

fn setup() -> (ModelScene, ProceduralConfig, SculptConfig) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let pg = ProceduralConfig::load_from_crate_dir(&dir.join("../procedural-geometry")).unwrap();
    let cfg = SculptConfig::load_from_crate_dir(dir).unwrap();
    let asset = build_default_building_asset(&pg).unwrap();
    let mut file = SceneFile {
        node_names: vec!["District".into(), "Tower, 東".into()],
        ..Default::default()
    };
    for (parent, x) in [(None, 100.0), (Some(0), 3.0)] {
        file.scene.hierarchy.nodes.push(Node {
            parent,
            mesh: None,
            transform: Transform {
                translation: Vec3::new(x, 0.0, 0.0),
                ..Default::default()
            },
        });
    }
    file.scene.layers.push(Layer {
        id: 7,
        name: "Buildings".into(),
        visible: true,
    });
    file.scene.instances.push(7, 1, 0.5, 0.125).unwrap();
    (ModelScene::new(file, 1, asset, &pg, &cfg).unwrap(), pg, cfg)
}

fn dab([x, y, z]: [f32; 3]) -> Edit {
    Edit::Dab(SculptDab {
        x: x.into(),
        y: y.into(),
        z: z.into(),
        radius: 0.125,
        strength: 0.1,
        pressure: 0.5,
        spacing: 0.1,
        stabilizer: 0.5,
        timestamp_us: 1200,
    })
}

#[test]
fn reopen_sculpted_building_and_reuse_generator() {
    let (mut model, pg, cfg) = setup();
    let initial = model.file().scene.meshes[0].clone();
    assert_eq!(initial.indices.len(), 3 * 12 * 3);
    model.edit(Edit::Width(6.0)).unwrap();
    model.edit(Edit::Floors(2)).unwrap();
    let generated = model.file().scene.meshes[0].clone();
    assert_eq!(generated.positions.len(), 16);
    assert_eq!(generated.positions[0], [-3.0, 0.0, -3.0]);
    assert_eq!(generated.positions[14], [3.0, 6.0, 3.0]);
    assert_eq!(generated.indices.len(), 2 * 12 * 3);
    model.edit(Edit::Subdivide(1)).unwrap();
    let refined = model.file().scene.meshes[0].clone();
    assert_eq!(refined.indices.len(), 2 * 12 * 6 * 3);
    let before = refined.positions[0];
    model.edit(dab(before)).unwrap();
    let edited = model.file().scene.meshes[0].clone();
    assert_eq!(edited.indices, refined.indices);
    let after = edited.positions[0];
    let displacement = (0..3)
        .map(|i| (after[i] - before[i]).powi(2))
        .sum::<f32>()
        .sqrt();
    assert!((displacement - 0.05).abs() < 1e-6, "{displacement}");
    assert_eq!(edited.positions[1..], refined.positions[1..]);

    let scratch = find_broadsword_scratch_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let text = model.serialize();
    let scene_path = write_scratch_artifact(
        &scratch,
        &cfg.artifact_subdir,
        "building.scene",
        text.as_bytes(),
    )
    .unwrap();
    drop(model);
    let disk = std::fs::read_to_string(&scene_path).unwrap();
    let mut reopened = ModelScene::open(&disk, &pg, &cfg).unwrap();
    assert_eq!(reopened.serialize(), text);
    let file = reopened.file();
    assert_eq!(file.node_names, ["District", "Tower, 東"]);
    assert_eq!(file.scene.visible_instances(), [0]);
    assert_eq!(file.scene.instances.nodes(), &[1]);
    let hierarchy = &file.scene.hierarchy;
    assert_eq!(hierarchy.nodes[0].mesh, None);
    assert_eq!(hierarchy.nodes[1].mesh, Some(0));
    assert_eq!(
        hierarchy.world_matrices().unwrap()[1]
            .transform_point3(Vec3::default())
            .x,
        103.0
    );
    assert_eq!(file.scene.meshes[0], edited);

    let asset_path = scene_path.with_extension("pg");
    reopened.asset().save_atomic(&asset_path, &pg).unwrap();
    let asset = ProceduralAsset::load_file(&asset_path, &pg).unwrap();
    let mut alternate = asset.instantiate(&pg).unwrap();
    alternate.set_floors(5, &pg).unwrap();
    alternate.set_width(8.0, &pg).unwrap();
    let (other, _) = alternate.evaluate_mesh(&pg).unwrap();
    assert_eq!(other.faces.len(), 30);
    assert_eq!(other.positions[38], [4.0, 15.0, 4.0]);
    assert_eq!(reopened.file().scene.meshes[0], edited);
    println!(
        "reopened scene_bytes={} asset_bytes={} base_tris=24 refined_tris=144 displacement={displacement} alternate_quads={}",
        disk.len(),
        asset.serialize().len(),
        other.faces.len()
    );

    assert!(reopened.undo().unwrap());
    assert_eq!(reopened.file().scene.meshes[0], refined);
    let mut branch = ModelScene::open(&reopened.serialize(), &pg, &cfg).unwrap();
    assert_eq!(branch.history().1.len(), 1);
    assert_eq!(branch.file().scene.meshes[0], refined);
    assert!(branch.redo().unwrap());
    assert_eq!(branch.file().scene.meshes[0], edited);
    assert!(!branch.redo().unwrap());
    for _ in 0..4 {
        assert!(branch.undo().unwrap());
    }
    assert_eq!(branch.file().scene.meshes[0], initial);
    assert!(!branch.undo().unwrap());
    branch.edit(Edit::Floors(1)).unwrap();
    assert_eq!(branch.file().scene.meshes[0].indices.len(), 36);
    assert!(!branch.redo().unwrap());
}

#[test]
fn errors_preserve_mesh_and_redo_and_corrupt_replay_is_refused() {
    let (mut model, pg, cfg) = setup();
    model.edit(Edit::Subdivide(1)).unwrap();
    model
        .edit(dab(model.file().scene.meshes[0].positions[0]))
        .unwrap();
    model.undo().unwrap();
    let text = model.serialize();
    let before = model.file().scene.meshes[0].clone();
    for bad in [
        Edit::Subdivide(usize::MAX),
        Edit::Width(4.0),
        dab([500.0; 3]),
        dab([f32::NAN; 3]),
    ] {
        assert!(model.edit(bad).is_err());
        assert_eq!(model.serialize(), text);
        assert_eq!(model.file().scene.meshes[0], before);
    }
    let (head, _) = text.rsplit_once("\ndab ").unwrap();
    let missed = format!("{head}\ndab 500,500,500,0.125,0.1,0.5,0.1,0.5,1200\n");
    assert!(matches!(
        ModelScene::open(&missed, &pg, &cfg),
        Err(ModelError::NoContact)
    ));
    for corrupt in [
        text.replace("model_scene_v1", "model_scene_v2"),
        text.replace("pg_asset_v1", "pg_asset_v9"),
        text.trim_end().to_owned(),
        format!("{text}width 2\n"),
        text.replace("subdivide 1", "subdivide 99999999"),
    ] {
        assert!(ModelScene::open(&corrupt, &pg, &cfg).is_err());
    }
    assert!(model.redo().unwrap());
    assert_ne!(model.file().scene.meshes[0], before);
}

#[test]
fn reject_compounding_subdivision_before_expansion() {
    let (mut model, pg, cfg) = setup();
    model.edit(Edit::Floors(64)).unwrap();
    // 768 triangles * 6 * 4^3 = 294,912 triangles in one operation.
    assert!(matches!(
        model.edit(Edit::Subdivide(4)),
        Err(ModelError::Limit)
    ));
    let payload = model.serialize();
    let (meta, body) = payload.split_once('\n').unwrap();
    let expanded = format!(
        "{meta}\n{}subdivide 1\nsubdivide 1\nsubdivide 1\n",
        body.replacen("1 1 1 ", "1 1 4 ", 1)
    );
    assert!(matches!(
        ModelScene::open(&expanded, &pg, &cfg),
        Err(ModelError::Limit)
    ));
}

#[test]
fn refuses_unbound_mesh_or_invalid_attachment_and_lengths() {
    let (model, pg, cfg) = setup();
    let mut file = SceneFile::default();
    file.node_names.push("Occupied".into());
    file.scene.hierarchy.nodes.push(Node {
        parent: None,
        mesh: Some(0),
        transform: Transform::default(),
    });
    file.scene.meshes.push(model.file().scene.meshes[0].clone());
    assert!(matches!(
        ModelScene::new(file, 0, model.asset().clone(), &pg, &cfg),
        Err(ModelError::Scene(
            scene::format::FormatError::MeshNotStored { .. }
        ))
    ));
    let text = model.serialize();
    let (schema, rest) = text.split_once('\n').unwrap();
    let bad_target = format!("{schema}\n{}", rest.replacen("1 0 0 ", "2 0 0 ", 1));
    assert!(matches!(
        ModelScene::open(&bad_target, &pg, &cfg),
        Err(ModelError::UnknownNode)
    ));
    let (_, body) = rest.split_once('\n').unwrap();
    let bad_lengths = format!("{schema}\n1 0 0 {} 0\n{body}", usize::MAX);
    assert!(matches!(
        ModelScene::open(&bad_lengths, &pg, &cfg),
        Err(ModelError::InvalidFile)
    ));
}
