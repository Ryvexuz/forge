//! Check the explicit-mesh publisher using two different source sizes and
//! independently recompute signed volumes from the exported triangle lists.

use crate::scratch;

use asset_db::{AssetDb, sha256_hex};
use desktop_studio::dcc_lod_bridge::{
    DccLodBridgeError, DccLodBridgeReport, DccMeshLodSpec, METRICS_CSV_HEADER,
    run_dcc_lod_bridge_from_mesh,
};
use mediaio::{limits::DecodeLimits, png::decode_png_raw};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct Model {
    positions: Vec<[f64; 3]>,
    triangles: Vec<[u32; 3]>,
    spec: DccMeshLodSpec,
}

fn scenario(radius: f64) -> Model {
    let source = mesh_kernel::r#gen::icosphere(2).unwrap();
    let positions = source
        .vertices
        .iter()
        .map(|v| [v[0] * radius, v[1] * radius, v[2] * radius])
        .collect();
    let triangles = source
        .triangles
        .iter()
        .map(|t| [t[0] as u32, t[1] as u32, t[2] as u32])
        .collect();
    let mut spec = DccMeshLodSpec::new("selected");
    spec.lod_ratios = vec![0.5, 0.25];
    spec.preview_width = 192;
    spec.preview_height = 128;
    Model {
        positions,
        triangles,
        spec,
    }
}

fn publish(
    model: &Model,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<DccLodBridgeReport, DccLodBridgeError> {
    run_dcc_lod_bridge_from_mesh(&model.spec, &model.positions, &model.triangles, dir, db)
}

fn inspect_obj(path: &Path) -> (usize, usize, f64) {
    let mut vertices: Vec<[f64; 3]> = Vec::new();
    let mut faces = 0;
    let mut volume = 0.;
    for line in fs::read_to_string(path).unwrap().lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["v", x, y, z] => {
                vertices.push([x.parse().unwrap(), y.parse().unwrap(), z.parse().unwrap()])
            }
            ["f", a, b, c] => {
                let [a, b, c] = [a, b, c].map(|v| vertices[v.parse::<usize>().unwrap() - 1]);
                volume += (a[0] * (b[1] * c[2] - b[2] * c[1])
                    + a[1] * (b[2] * c[0] - b[0] * c[2])
                    + a[2] * (b[0] * c[1] - b[1] * c[0]))
                    / 6.;
                faces += 1;
            }
            ["o", _] | ["#", ..] => {}
            _ => panic!("unexpected OBJ line {line}"),
        }
    }
    assert!(volume.is_finite() && volume > 0.);
    (vertices.len(), faces, volume)
}

fn check(report: &DccLodBridgeReport, model: &Model, db: &AssetDb) {
    assert_eq!(report.lods[0].positions, model.positions);
    assert_eq!(report.lods[0].triangles, model.triangles);
    assert_eq!(report.artifacts.len(), report.lods.len() + 4);
    for art in &report.artifacts {
        let data = fs::read(&art.path).unwrap();
        assert_eq!(sha256_hex(&data), art.sha256);
        let record = db.get(art.asset_id).unwrap();
        assert_eq!(record.metadata["source"], "explicit_mesh");
        assert!(record.payload.as_slice() == data.as_slice());
    }
    let path = |role: &str| &report.artifact(role).unwrap().path;
    let preview = decode_png_raw(
        &fs::read(path("preview_png")).unwrap(),
        &DecodeLimits::standard_4k(),
    )
    .unwrap();
    assert_eq!(
        (preview.width, preview.height),
        (model.spec.preview_width, model.spec.preview_height)
    );
    let csv = fs::read_to_string(path("metrics_csv")).unwrap();
    let mut rows = csv.lines();
    assert_eq!(rows.next(), Some(METRICS_CSV_HEADER));
    let mut previous = usize::MAX;
    for (i, lod) in report.lods.iter().enumerate() {
        let (vertices, faces, volume) = inspect_obj(path(&format!("lod{i}")));
        assert_eq!(vertices, lod.metrics.vertex_count);
        assert_eq!(faces, lod.metrics.triangle_count);
        assert!(faces < previous);
        previous = faces;
        let ratio = faces as f64 / model.triangles.len() as f64;
        assert_eq!(ratio, lod.achieved_ratio);
        assert_eq!(ratio, lod.target_ratio);
        assert!((volume - lod.metrics.volume).abs() < 1e-7);
        let row: Vec<_> = rows.next().unwrap().split(',').collect();
        assert_eq!(row[0].parse::<usize>().unwrap(), i);
        assert_eq!(row[3].parse::<usize>().unwrap(), faces);
        assert_eq!(row[6].parse::<f64>().unwrap(), ratio);
        assert!((row[18].parse::<f64>().unwrap() - volume).abs() < 1e-6);
    }
    assert!(rows.next().is_none());
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn exercise(block: impl FnOnce(&Path, &mut dyn FnMut())) {
    let root = Scratch(scratch::create_dir(
        env!("CARGO_TARGET_TMPDIR"),
        "lod-rollback",
    ));
    let mut db = AssetDb::new();
    let first_spec = scenario(1.0);
    let first = publish(&first_spec, &root.0, &mut db).unwrap();
    check(&first, &first_spec, &db);
    let note = first.out_dir.join("my notes");
    fs::write(&note, "independent").unwrap();
    let previous = db.clone();

    let spec = scenario(1.25);
    let mut failed = false;
    block(&first.artifact("manifest").unwrap().path, &mut || {
        let result = publish(&spec, &root.0, &mut db);
        assert!(matches!(result, Err(DccLodBridgeError::Io { .. })));
        failed = true;
    });
    assert!(failed);
    assert!(db.records().eq(previous.records()));
    for record in previous.records() {
        assert_eq!(db.dependencies(record.id), previous.dependencies(record.id));
    }
    assert_eq!(fs::read(&note).unwrap(), b"independent");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    check(&first, &first_spec, &db);

    let retry = publish(&spec, &root.0, &mut db).unwrap();
    assert_ne!(retry.lods[0].metrics.volume, first.lods[0].metrics.volume);
    check(&retry, &spec, &db);
    assert_eq!(fs::read(&note).unwrap(), b"independent");
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
    let clean = publish(&scenario(1.25), &root.0.join("clean"), &mut AssetDb::new()).unwrap();
    assert_eq!(retry.lods[0].metrics.volume, clean.lods[0].metrics.volume);
    assert_eq!(retry.base, clean.base);

    assert_eq!(retry.lods, clean.lods);
}

#[test]
fn occupied_final_member_leaves_previous_outputs_intact() {
    exercise(|target, update| {
        let held = target.with_extension("held");
        fs::rename(target, &held).unwrap();
        fs::create_dir(target).unwrap();
        fs::write(target.join("notes"), "keep").unwrap();
        update();
        assert_eq!(fs::read(target.join("notes")).unwrap(), b"keep");
        fs::rename(target, target.with_extension("moved")).unwrap();
        fs::rename(held, target).unwrap();
    });
}

#[cfg(unix)]
#[test]
fn backup_denial_leaves_outputs_and_dependencies_retriable() {
    use std::os::unix::fs::PermissionsExt;
    exercise(|target, update| {
        let job = target.parent().unwrap();
        let permissions = job.metadata().unwrap().permissions();
        fs::set_permissions(job, fs::Permissions::from_mode(0o555)).unwrap();
        update();
        fs::set_permissions(job, permissions).unwrap();
    });
}

#[cfg(windows)]
#[test]
fn final_member_in_use_restores_prior_installs_then_allows_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    exercise(|target, update| {
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(target)
            .unwrap();
        update();
        drop(open);
    });
}
