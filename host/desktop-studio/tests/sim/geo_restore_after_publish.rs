//! A synced terrain document must roll back with the files, index and asset DB.
use crate::scratch;

use desktop_studio::{
    DesktopStudioApp as App, geo_real_import::GEO_IMPORTED_TERRAIN_DOC_KEY as TERRAIN,
    project_docs::artifact_index::DOC_KEY as INDEX,
};
use gis_core::DemGrid;
use gis_core::facade::GeoRaster;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_dem(path: &Path, scale: f64) {
    let dem = DemGrid {
        ncols: 7,
        nrows: 5,
        xllcorner: 595_600.0,
        yllcorner: 5_181_050.0,
        cellsize: 30.0,
        nodata: -9999.0,
        data: (0..35).map(|i| 100.0 + scale * f64::from(i)).collect(),
    };
    GeoRaster::from_dem_grid(&dem, "EPSG:32610")
        .unwrap()
        .write_geotiff(path)
        .unwrap();
}

fn tree(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut contents = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            contents.extend(tree(&path));
            contents.insert(path, None);
        } else {
            let bytes = fs::read(&path).unwrap();
            contents.insert(path, Some(bytes));
        }
    }
    contents
}

fn check_rollback(block_file: bool) {
    let folder = Folder(scratch::create_dir(
        foundation::native::resolve_scratch_dir(None),
        "geo-publication",
    ));
    let project = folder.0.join("site.bssession");
    let a = folder.0.join("ridge_a.tif");
    let b = folder.0.join("ridge_b.tif");
    write_dem(&a, 1.0);
    write_dem(&b, 2.0);
    let mut app = App::new_cpu_preview();
    app.save_project_as(&project).unwrap();
    app.import_dem_from_path(&a).unwrap();
    app.run_geo_live_terrain("ridge", None).unwrap();
    app.save_project().unwrap();
    let old = app.project_doc(TERRAIN).unwrap();
    app.import_dem_from_path(&b).unwrap();
    let updated = app.project_doc(TERRAIN).unwrap();
    assert_ne!(old, updated);
    // Recreate the older staged document while the DB contains a more recent DEM.
    app.set_project_doc(TERRAIN, old.clone()).unwrap();
    let mut index = app.artifact_index().unwrap();
    let omitted = index
        .records()
        .find(|r| r.path().ends_with(".csv"))
        .unwrap()
        .clone();
    let missing = folder.0.join(omitted.path());
    fs::rename(&missing, folder.0.join("baseline.csv")).unwrap();
    if block_file {
        fs::create_dir(&missing).unwrap();
        fs::write(missing.join("notes.txt"), b"unrelated").unwrap();
    } else {
        // Replace three owned files and install one new file before the larger
        // index exhausts the actual 8 MiB studio document budget.
        index.remove(omitted.uri()).unwrap();
        app.set_artifact_index(index.clone()).unwrap();
        let size: usize = app
            .capture_session()
            .studio_docs()
            .map(|(_, text)| text.len())
            .sum();
        let growth = updated.len().saturating_sub(old.len());
        app.set_project_doc("padding", "x".repeat((8 << 20) - size - growth))
            .unwrap();
    }
    assert!(app.sync_remembered_geo_terrain_doc().unwrap());
    assert_eq!(app.project_doc(TERRAIN).as_ref(), Some(&updated));
    app.set_project_doc(TERRAIN, old.clone()).unwrap();
    let files = tree(&folder.0);
    let db = app.workspace.context.doc.db.clone();
    let index_text = app.project_doc(INDEX);
    let error = app.run_geo_live_terrain("ridge", None).unwrap_err();
    if block_file {
        assert!(error.contains("regular file"), "{error}");
    } else {
        assert!(
            error.contains("studio documents exceed the project size limit"),
            "{error}"
        );
    }
    assert_eq!(tree(&folder.0), files);
    assert_eq!(app.project_doc(TERRAIN).as_ref(), Some(&old));
    assert_eq!(app.project_doc(INDEX), index_text);
    assert_eq!(app.artifact_index().unwrap(), index);
    let after = &app.workspace.context.doc.db;
    assert_eq!(after.asset_count(), db.asset_count());
    for record in db.records() {
        assert_eq!(after.get_by_uri(&record.uri), Some(record));
        assert_eq!(after.dependencies(record.id), db.dependencies(record.id));
        assert_eq!(after.provenance(record.id), db.provenance(record.id));
    }
    if block_file {
        fs::rename(&missing, folder.0.join("kept-notes")).unwrap();
    } else {
        app.remove_project_doc("padding").unwrap();
    }
    let reply = app.run_geo_live_terrain("ridge", None).unwrap();
    assert!(reply.contains("imported=ridge_b"), "{reply}");
    assert_eq!(app.project_doc(TERRAIN).as_ref(), Some(&updated));
    assert_eq!(app.check_project_artifacts().unwrap().intact, 4);
    app.save_project().unwrap();
    let mut reopened = App::new_cpu_preview();
    assert_eq!(reopened.open_project_checked(&project).unwrap().intact, 4);
    assert_eq!(reopened.project_doc(TERRAIN).as_ref(), Some(&updated));
    assert_eq!(
        reopened.remembered_geo_terrain().unwrap().unwrap().name,
        "ridge_b"
    );
}

#[test]
fn existing_terrain_survives_a_blocked_file_after_sync() {
    check_rollback(true);
}

#[test]
fn existing_terrain_survives_a_rejected_index_after_sync_and_all_file_moves() {
    check_rollback(false);
}
