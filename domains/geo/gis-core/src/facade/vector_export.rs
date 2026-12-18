//! Opt-in GDAL/OGR vector export (GeoPackage / GeoJSON) and DEM contour extraction (`GAP9-06`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::gdal_native::{
    GdalDataType, GdalGeometry, GdalRuntime, GdalSpatialRef, OgrFieldType, OgrWkbGeometryType,
    RasterSpec,
};

use super::{
    CalibratedGeoRaster, CrsInfo, GeoBounds, GeoFeature, GeoGeometry, GeoLayer, GeoVector, GisError,
};

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

impl GeoVector {
    /// Exports this vector dataset (1 or more layers) to a GeoPackage (`.gpkg`) file via GDAL/OGR.
    ///
    /// Preserves each layer's name, CRS, structured 2D geometries (all six [`GeoGeometry`]
    /// variants including polygon interior holes and multi-part geometries), and feature
    /// attributes. Writes are staged in a unique sibling directory and atomically renamed into
    /// place only after GDAL flushes and closes the dataset cleanly.
    ///
    /// Rejects empty datasets, empty/duplicate layer names, invalid/non-finite geometries,
    /// empty/conflicting attribute keys, non-UTF-8 output paths, `..` path traversal, and
    /// symlinked destinations or any symlinked ancestor directory in the output parent path with
    /// [`GisError::InvalidInput`]. Empty-string attribute values are written as empty strings,
    /// but [`GeoVector::open`] omits empty values on read-back.
    pub fn write_geopackage(&self, path: &Path) -> Result<(), GisError> {
        validate_vector_layers(&self.layers, VectorExportDriver::GeoPackage)?;
        write_vector_staged(&self.layers, path, VectorExportDriver::GeoPackage)
    }

    /// Exports this single-layer vector dataset to a GeoJSON (`.geojson`) file via GDAL/OGR.
    ///
    /// Preserves layer name, CRS, structured 2D geometries (with high coordinate precision for
    /// lossless round-trips), and feature attributes. Writes are staged in a unique sibling
    /// directory and atomically renamed into place only after GDAL flushes and closes the dataset
    /// cleanly.
    ///
    /// Rejects empty or multi-layer datasets (`layers.len() != 1`), empty layer names,
    /// invalid/non-finite geometries, empty attribute keys, non-UTF-8 output paths, `..` path
    /// traversal, and symlinked destinations or any symlinked ancestor directory in the output
    /// parent path with [`GisError::InvalidInput`]. Empty-string attribute values are written as
    /// empty strings, but [`GeoVector::open`] omits empty values on read-back.
    pub fn write_geojson(&self, path: &Path) -> Result<(), GisError> {
        validate_vector_layers(&self.layers, VectorExportDriver::GeoJson)?;
        write_vector_staged(&self.layers, path, VectorExportDriver::GeoJson)
    }
}

impl CalibratedGeoRaster {
    /// Extracts elevation contour polylines from this calibrated raster via native GDAL
    /// `GDALContourGenerate`.
    ///
    /// Materializes calibrated `f64` elevations (`raw * scale + offset` for valid cells, and a
    /// finite out-of-range sentinel strictly outside the valid range for raw `NoData`/non-finite
    /// cells) into an in-memory GDAL `"MEM"` `Float64` raster dataset with this raster's
    /// geotransform, CRS, and `NoData` value. Runs `GDALContourGenerate` into an in-memory OGR
    /// `LineString` layer (`"contours"`) carrying `"id"` (`Integer`) and `"elev_m"` (`Real`)
    /// attributes, and returns the result as a single-layer [`GeoVector`] preserving the raster's
    /// CRS.
    ///
    /// Rejects non-positive or non-finite `interval`, or non-finite `base`, with
    /// [`GisError::InvalidInput`].
    pub fn extract_contours(&self, interval: f64, base: f64) -> Result<GeoVector, GisError> {
        if !interval.is_finite() || interval <= 0.0 {
            return Err(GisError::InvalidInput(format!(
                "contour interval must be finite and positive, got {interval}"
            )));
        }
        if !base.is_finite() {
            return Err(GisError::InvalidInput(format!(
                "contour base must be finite, got {base}"
            )));
        }
        self.calibration().validate()?;

        let width = self.width();
        let height = self.height();
        if width == 0 || height == 0 {
            return Err(GisError::InvalidInput(format!(
                "cannot extract contours from empty raster {width}x{height}"
            )));
        }
        let w = i32::try_from(width)
            .map_err(|_| GisError::InvalidInput("raster width exceeds i32".into()))?;
        let h = i32::try_from(height)
            .map_err(|_| GisError::InvalidInput("raster height exceeds i32".into()))?;
        let cell_count = width
            .checked_mul(height)
            .ok_or_else(|| GisError::InvalidInput("raster dimensions overflow".into()))?;

        let mut calibrated = Vec::with_capacity(cell_count);
        let mut min_valid = f64::INFINITY;
        let mut max_valid = f64::NEG_INFINITY;
        let mut has_valid = false;
        let mut has_nodata = false;

        for row in 0..height {
            for col in 0..width {
                if let Some(v) = self.value_at(col, row) {
                    min_valid = min_valid.min(v);
                    max_valid = max_valid.max(v);
                    has_valid = true;
                    calibrated.push(v);
                } else {
                    has_nodata = true;
                    calibrated.push(f64::NAN);
                }
            }
        }

        let nodata_sentinel = if has_valid {
            choose_nodata_sentinel(min_valid, max_valid)?
        } else {
            -9999.0
        };
        if has_nodata {
            for v in &mut calibrated {
                if v.is_nan() {
                    *v = nodata_sentinel;
                }
            }
        }

        let rt = GdalRuntime::global()?;
        let srs = srs_from_crs_info(rt, self.crs())?;

        let mut mem_raster = rt.create_raster(
            "MEM",
            Path::new(""),
            RasterSpec {
                width: w,
                height: h,
                bands: 1,
                data_type: GdalDataType::Float64,
            },
            &[],
        )?;
        mem_raster.set_spatial_ref(&srs)?;
        mem_raster.set_geo_transform(&self.geo_transform())?;
        let mut band = mem_raster.band(1)?;
        band.set_nodata_value(nodata_sentinel)?;
        band.write_f64(0, 0, w, h, &calibrated)?;

        let mut mem_vector = rt.create_vector("MEM", Path::new(""), &[])?;
        let mut layer =
            mem_vector.create_layer("contours", Some(&srs), OgrWkbGeometryType::LineString, &[])?;
        layer.create_field("id", OgrFieldType::Integer)?;
        layer.create_field("elev_m", OgrFieldType::Real)?;

        band.generate_contours(
            interval,
            base,
            &[],
            Some(nodata_sentinel),
            &mut layer,
            Some(0),
            Some(1),
        )?;

        let crs = match layer.spatial_ref() {
            Some(layer_srs) => Some(CrsInfo::from_gdal_srs(&layer_srs)?),
            None => Some(self.crs().clone()),
        };

        layer.reset_reading();
        let mut features = Vec::new();
        let mut layer_bounds: Option<GeoBounds> = None;
        while let Some(feat) = layer.next_feature() {
            let Some(ogr_geom) = feat.structured_geometry_2d() else {
                continue;
            };
            let geometry = GeoGeometry::from_ogr(ogr_geom);
            if let Some(fb) = geometry.bounds() {
                layer_bounds = Some(match layer_bounds {
                    Some(acc) => acc.union(fb),
                    None => fb,
                });
            }
            let mut properties = BTreeMap::new();
            for (k, v) in feat.all_fields_as_strings() {
                if !v.is_empty() {
                    properties.insert(k, v);
                }
            }
            features.push(GeoFeature {
                fid: feat.fid(),
                geometry,
                properties,
            });
        }

        Ok(GeoVector {
            layers: vec![GeoLayer {
                name: "contours".to_string(),
                crs,
                features,
                bounds: layer_bounds,
            }],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VectorExportDriver {
    GeoPackage,
    GeoJson,
}

impl VectorExportDriver {
    fn gdal_name(self) -> &'static str {
        match self {
            Self::GeoPackage => "GPKG",
            Self::GeoJson => "GeoJSON",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::GeoPackage => "gpkg",
            Self::GeoJson => "geojson",
        }
    }
}

fn write_vector_staged(
    layers: &[GeoLayer],
    dest: &Path,
    driver: VectorExportDriver,
) -> Result<(), GisError> {
    let parent = validate_output_path(dest)?;
    let rt = GdalRuntime::global()?;
    let staging = StagingDir::create(parent, driver.extension())?;

    {
        let mut ds = rt.create_vector(driver.gdal_name(), staging.staged_file(), &[])?;
        for layer in layers {
            write_layer(&mut ds, rt, layer, driver)?;
        }
        ds.flush_cache()?;
        ds.close()?;
    }

    staging.commit(dest)
}

fn write_layer(
    ds: &mut crate::gdal_native::GdalDataset,
    rt: GdalRuntime,
    layer: &GeoLayer,
    driver: VectorExportDriver,
) -> Result<(), GisError> {
    let srs = match &layer.crs {
        Some(crs) => Some(srs_from_crs_info(rt, crs)?),
        None => None,
    };
    let geom_type = infer_layer_geom_type(&layer.features);

    let mut field_names = BTreeSet::new();
    for feat in &layer.features {
        for key in feat.properties.keys() {
            field_names.insert(key.as_str());
        }
    }

    let mut owned_options: Vec<String> = Vec::new();
    match driver {
        VectorExportDriver::GeoPackage => {
            if field_names.iter().any(|k| k.eq_ignore_ascii_case("fid")) {
                let fid_col = choose_non_colliding_column(&field_names, "_broadsword_fid");
                owned_options.push(format!("FID={fid_col}"));
            }
            if field_names.iter().any(|k| k.eq_ignore_ascii_case("geom")) {
                let geom_col = choose_non_colliding_column(&field_names, "_broadsword_geom");
                owned_options.push(format!("GEOMETRY_NAME={geom_col}"));
            }
        }
        VectorExportDriver::GeoJson => {
            owned_options.push("RFC7946=NO".to_string());
            owned_options.push("WRITE_NAME=YES".to_string());
            owned_options.push("COORDINATE_PRECISION=15".to_string());
        }
    }
    let option_refs: Vec<&str> = owned_options.iter().map(String::as_str).collect();

    let mut ogr_layer = ds.create_layer(&layer.name, srs.as_ref(), geom_type, &option_refs)?;
    for &field_name in &field_names {
        ogr_layer.create_field(field_name, OgrFieldType::String)?;
    }

    for feat in &layer.features {
        let mut ogr_feat = ogr_layer.new_feature()?;
        let ogr_geom = geo_geometry_to_gdal(rt, &feat.geometry)?;
        ogr_feat.set_geometry(&ogr_geom)?;
        for (k, v) in &feat.properties {
            ogr_feat.set_field_str(k, v)?;
        }
        ogr_layer.create_feature(&ogr_feat)?;
    }

    Ok(())
}

fn choose_non_colliding_column(existing: &BTreeSet<&str>, base: &str) -> String {
    if !existing.iter().any(|k| k.eq_ignore_ascii_case(base)) {
        return base.to_string();
    }
    let mut suffix = 1_u64;
    loop {
        let candidate = format!("{base}_{suffix}");
        if !existing.iter().any(|k| k.eq_ignore_ascii_case(&candidate)) {
            return candidate;
        }
        suffix += 1;
    }
}

fn validate_vector_layers(layers: &[GeoLayer], driver: VectorExportDriver) -> Result<(), GisError> {
    if layers.is_empty() {
        return Err(GisError::InvalidInput(
            "cannot export an empty GeoVector with zero layers".into(),
        ));
    }
    if driver == VectorExportDriver::GeoJson && layers.len() != 1 {
        return Err(GisError::InvalidInput(format!(
            "GeoJSON export requires exactly 1 layer, got {}",
            layers.len()
        )));
    }

    let mut seen_names = BTreeSet::new();
    let mut seen_lower = BTreeSet::new();
    for (layer_idx, layer) in layers.iter().enumerate() {
        if layer.name.trim().is_empty() {
            return Err(GisError::InvalidInput(format!(
                "layer at index {layer_idx} has an empty name"
            )));
        }
        if layer.name.contains('\0') {
            return Err(GisError::InvalidInput(format!(
                "layer name `{}` contains interior NUL byte",
                layer.name
            )));
        }
        if !seen_names.insert(layer.name.as_str()) {
            return Err(GisError::InvalidInput(format!(
                "duplicate layer name `{}`",
                layer.name
            )));
        }
        if driver == VectorExportDriver::GeoPackage
            && !seen_lower.insert(layer.name.to_ascii_lowercase())
        {
            return Err(GisError::InvalidInput(format!(
                "GeoPackage layer name `{}` collides case-insensitively with another layer",
                layer.name
            )));
        }

        if let Some(crs) = &layer.crs
            && crs.definition().trim().is_empty()
        {
            return Err(GisError::InvalidInput(format!(
                "layer `{}` has an empty CRS definition",
                layer.name
            )));
        }

        let mut layer_keys_lower: BTreeMap<String, &str> = BTreeMap::new();
        for (feat_idx, feat) in layer.features.iter().enumerate() {
            validate_geometry(&feat.geometry).map_err(|msg| {
                GisError::InvalidInput(format!(
                    "layer `{}` feature {feat_idx} has invalid geometry: {msg}",
                    layer.name
                ))
            })?;
            for (k, v) in &feat.properties {
                if k.is_empty() {
                    return Err(GisError::InvalidInput(format!(
                        "layer `{}` feature {feat_idx} has an empty attribute key",
                        layer.name
                    )));
                }
                if k.contains('\0') {
                    return Err(GisError::InvalidInput(format!(
                        "layer `{}` feature {feat_idx} attribute key `{k}` contains NUL byte",
                        layer.name
                    )));
                }
                if v.contains('\0') {
                    return Err(GisError::InvalidInput(format!(
                        "layer `{}` feature {feat_idx} attribute `{k}` value contains NUL byte",
                        layer.name
                    )));
                }
                if driver == VectorExportDriver::GeoPackage {
                    let lower = k.to_ascii_lowercase();
                    if let Some(&prev) = layer_keys_lower.get(&lower)
                        && prev != k.as_str()
                    {
                        return Err(GisError::InvalidInput(format!(
                            "layer `{}` has attribute keys `{prev}` and `{k}` that collide case-insensitively in GeoPackage",
                            layer.name
                        )));
                    }
                    layer_keys_lower.insert(lower, k.as_str());
                }
            }
        }
    }

    Ok(())
}

fn validate_coords_finite(pts: &[(f64, f64)]) -> Result<(), String> {
    for &(x, y) in pts {
        if !x.is_finite() || !y.is_finite() {
            return Err(format!("non-finite coordinate ({x}, {y})"));
        }
    }
    Ok(())
}

fn validate_polygon_rings(
    exterior: &[(f64, f64)],
    interiors: &[Vec<(f64, f64)>],
) -> Result<(), String> {
    if exterior.len() < 4 {
        return Err(format!(
            "polygon exterior ring must have at least 4 vertices, got {}",
            exterior.len()
        ));
    }
    validate_coords_finite(exterior)?;
    for (idx, hole) in interiors.iter().enumerate() {
        if hole.len() < 4 {
            return Err(format!(
                "polygon interior ring {idx} must have at least 4 vertices, got {}",
                hole.len()
            ));
        }
        validate_coords_finite(hole)?;
    }
    Ok(())
}

fn validate_geometry(geom: &GeoGeometry) -> Result<(), String> {
    match geom {
        GeoGeometry::Point((x, y)) => {
            if !x.is_finite() || !y.is_finite() {
                return Err(format!("non-finite point coordinate ({x}, {y})"));
            }
            Ok(())
        }
        GeoGeometry::LineString(pts) => {
            if pts.len() < 2 {
                return Err(format!(
                    "linestring must have at least 2 vertices, got {}",
                    pts.len()
                ));
            }
            validate_coords_finite(pts)
        }
        GeoGeometry::Polygon {
            exterior,
            interiors,
        } => validate_polygon_rings(exterior, interiors),
        GeoGeometry::MultiPoint(pts) => {
            if pts.is_empty() {
                return Err("multipoint must contain at least 1 point".into());
            }
            validate_coords_finite(pts)
        }
        GeoGeometry::MultiLineString(lines) => {
            if lines.is_empty() {
                return Err("multilinestring must contain at least 1 line".into());
            }
            for (idx, line) in lines.iter().enumerate() {
                if line.len() < 2 {
                    return Err(format!(
                        "multilinestring part {idx} must have at least 2 vertices, got {}",
                        line.len()
                    ));
                }
                validate_coords_finite(line)?;
            }
            Ok(())
        }
        GeoGeometry::MultiPolygon(polys) => {
            if polys.is_empty() {
                return Err("multipolygon must contain at least 1 polygon".into());
            }
            for (exterior, interiors) in polys {
                validate_polygon_rings(exterior, interiors)?;
            }
            Ok(())
        }
    }
}

fn infer_layer_geom_type(features: &[GeoFeature]) -> OgrWkbGeometryType {
    let mut first: Option<OgrWkbGeometryType> = None;
    for feat in features {
        let ty = match &feat.geometry {
            GeoGeometry::Point(_) => OgrWkbGeometryType::Point,
            GeoGeometry::LineString(_) => OgrWkbGeometryType::LineString,
            GeoGeometry::Polygon { .. } => OgrWkbGeometryType::Polygon,
            GeoGeometry::MultiPoint(_) => OgrWkbGeometryType::MultiPoint,
            GeoGeometry::MultiLineString(_) => OgrWkbGeometryType::MultiLineString,
            GeoGeometry::MultiPolygon(_) => OgrWkbGeometryType::MultiPolygon,
        };
        match first {
            None => first = Some(ty),
            Some(prev) if prev != ty => return OgrWkbGeometryType::Unknown,
            Some(_) => {}
        }
    }
    first.unwrap_or(OgrWkbGeometryType::Unknown)
}

fn geo_geometry_to_gdal(rt: GdalRuntime, geom: &GeoGeometry) -> Result<GdalGeometry, GisError> {
    let g = match geom {
        GeoGeometry::Point((x, y)) => GdalGeometry::point_2d(rt, *x, *y)?,
        GeoGeometry::LineString(pts) => GdalGeometry::linestring_2d(rt, pts)?,
        GeoGeometry::Polygon {
            exterior,
            interiors,
        } => GdalGeometry::polygon_2d_with_holes(rt, exterior, interiors)?,
        GeoGeometry::MultiPoint(pts) => GdalGeometry::multipoint_2d(rt, pts)?,
        GeoGeometry::MultiLineString(lines) => GdalGeometry::multilinestring_2d(rt, lines)?,
        GeoGeometry::MultiPolygon(polys) => GdalGeometry::multipolygon_2d(rt, polys)?,
    };
    Ok(g)
}

fn srs_from_crs_info(rt: GdalRuntime, crs: &CrsInfo) -> Result<GdalSpatialRef, GisError> {
    let def = crs.definition();
    if def.trim().is_empty() {
        return Err(GisError::InvalidInput(
            "CRS definition must not be empty".into(),
        ));
    }
    Ok(rt.srs_from_user_input(def)?)
}

fn choose_nodata_sentinel(min_valid: f64, max_valid: f64) -> Result<f64, GisError> {
    let span = (max_valid - min_valid).abs();
    let margin = if span.is_finite() {
        span.max(min_valid.abs()).max(1.0)
    } else {
        min_valid.abs().max(1.0)
    };
    let lower = min_valid - margin - 1024.0;
    if lower.is_finite() && lower < min_valid {
        return Ok(lower);
    }
    let upper = max_valid + max_valid.abs().max(1.0) + 1024.0;
    if upper.is_finite() && upper > max_valid {
        return Ok(upper);
    }
    Err(GisError::InvalidInput(
        "unable to select a finite NoData sentinel outside calibrated raster range".into(),
    ))
}

fn validate_output_path(path: &Path) -> Result<&Path, GisError> {
    if path.as_os_str().is_empty() {
        return Err(GisError::InvalidInput(
            "output path must not be empty".into(),
        ));
    }
    let path_str = path.to_str().ok_or_else(|| {
        GisError::InvalidInput(format!(
            "output path is not valid UTF-8: {}",
            path.display()
        ))
    })?;
    if path_str.contains('\0') {
        return Err(GisError::InvalidInput(
            "output path must not contain NUL bytes".into(),
        ));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(GisError::InvalidInput(format!(
                "output path must not contain `..` traversal: {}",
                path.display()
            )));
        }
    }
    if path.file_name().is_none() {
        return Err(GisError::InvalidInput(format!(
            "output path must specify a file name: {}",
            path.display()
        )));
    }

    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };

    let mut cur = PathBuf::new();
    for comp in parent.components() {
        cur.push(comp.as_os_str());
        if matches!(comp, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(GisError::InvalidInput(format!(
                        "output path must not traverse symlinked directory: {}",
                        cur.display()
                    )));
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return Err(GisError::Io(format!(
                    "output parent directory does not exist: {}",
                    parent.display()
                )));
            }
            Err(err) => {
                return Err(GisError::Io(format!(
                    "failed to inspect output parent directory {}: {err}",
                    cur.display()
                )));
            }
        }
    }

    let parent_meta = fs::symlink_metadata(parent).map_err(|err| {
        GisError::Io(format!(
            "failed to inspect output parent directory {}: {err}",
            parent.display()
        ))
    })?;
    if parent_meta.file_type().is_symlink() {
        return Err(GisError::InvalidInput(format!(
            "output parent directory must not be a symlink: {}",
            parent.display()
        )));
    }
    if !parent_meta.is_dir() {
        return Err(GisError::InvalidInput(format!(
            "output parent is not a directory: {}",
            parent.display()
        )));
    }

    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(GisError::InvalidInput(format!(
                    "output destination must not be a symlink: {}",
                    path.display()
                )));
            }
            if meta.is_dir() {
                return Err(GisError::InvalidInput(format!(
                    "output destination is a directory: {}",
                    path.display()
                )));
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(GisError::Io(format!(
                "failed to inspect output destination {}: {err}",
                path.display()
            )));
        }
    }

    Ok(parent)
}

struct StagingDir {
    dir: PathBuf,
    file: PathBuf,
}

impl StagingDir {
    fn create(parent: &Path, extension: &str) -> Result<Self, GisError> {
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = parent.join(format!(".gis_export_{pid}_{seq}"));
            match fs::create_dir(&dir) {
                Ok(()) => {
                    let file = dir.join(format!("staged.{extension}"));
                    return Ok(Self { dir, file });
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(GisError::Io(format!(
                        "failed to create sibling staging directory {}: {err}",
                        dir.display()
                    )));
                }
            }
        }
        Err(GisError::Io(format!(
            "unable to allocate unique sibling staging directory in {}",
            parent.display()
        )))
    }

    fn staged_file(&self) -> &Path {
        &self.file
    }

    fn commit(self, dest: &Path) -> Result<(), GisError> {
        match fs::symlink_metadata(dest) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(GisError::InvalidInput(format!(
                    "output destination must not be a symlink: {}",
                    dest.display()
                )));
            }
            Ok(meta) if meta.is_dir() => {
                return Err(GisError::InvalidInput(format!(
                    "output destination is a directory: {}",
                    dest.display()
                )));
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(GisError::Io(format!(
                    "failed to inspect output destination {}: {err}",
                    dest.display()
                )));
            }
        }

        fs::rename(&self.file, dest).map_err(|err| {
            GisError::Io(format!(
                "failed to atomically rename staged output {} to {}: {err}",
                self.file.display(),
                dest.display()
            ))
        })?;
        let _ = fs::remove_dir_all(&self.dir);
        Ok(())
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
