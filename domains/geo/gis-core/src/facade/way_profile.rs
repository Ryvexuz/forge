//! Opt-in calibrated raster profiling along an OpenStreetMap way (`GAP7-02`).

use crate::osm::OsmDataset;
use crate::proj::LonLat;
use crate::proj_native::ProjContext;

use super::{CalibratedGeoRaster, GisError};

/// One sampled vertex along an OpenStreetMap way on a [`CalibratedGeoRaster`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WayProfileSample {
    /// OpenStreetMap node ID in way traversal order.
    pub node_id: u64,
    /// Cumulative WGS84 ellipsoidal geodesic distance from the first vertex in metres (`0.0` at
    /// the first vertex).
    pub distance_m: f64,
    /// Vertex position `(x, y)` in the raster's native CRS (`(lon_deg, lat_deg)` for `EPSG:4326`,
    /// projected easting/northing otherwise).
    pub raster_xy: (f64, f64),
    /// Bilinear calibrated raster value at `raster_xy` in [`WayProfile::unit_type`], or `None`
    /// when outside the raster footprint or touching raw NODATA / non-finite cells.
    pub value: Option<f64>,
}

/// Calibrated raster profile sampled at the original vertices of one OpenStreetMap way.
///
/// The band unit label is carried once on [`Self::unit_type`] rather than repeated per vertex,
/// matching [`CalibratedGeoRaster::unit_type`]. Repeated nodes, NODATA vertices, and
/// outside-raster vertices are preserved in traversal order with continuous cumulative WGS84
/// distance.
#[derive(Debug, Clone, PartialEq)]
pub struct WayProfile {
    /// OpenStreetMap way ID.
    pub way_id: u64,
    /// Band unit label (`GDALGetRasterUnitType`), or `None` when absent or empty.
    pub unit_type: Option<String>,
    /// Sampled vertices in way traversal order.
    pub samples: Vec<WayProfileSample>,
}

impl WayProfile {
    /// Returns the band's declared unit label, or `None` when absent or empty.
    pub fn unit_type(&self) -> Option<&str> {
        self.unit_type.as_deref().filter(|s| !s.is_empty())
    }

    /// Returns the sampled vertices in way traversal order.
    pub fn samples(&self) -> &[WayProfileSample] {
        &self.samples
    }

    /// Returns the number of vertex samples in this profile.
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// Returns `true` if the profiled way has no vertices.
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// Returns the total cumulative WGS84 geodesic length of the way in metres (`0.0` when empty
    /// or single-vertex).
    pub fn total_distance_m(&self) -> f64 {
        self.samples.last().map_or(0.0, |s| s.distance_m)
    }
}

impl CalibratedGeoRaster {
    /// Profiles one OpenStreetMap way at its original vertices on this calibrated raster.
    ///
    /// - Preserves vertex traversal order, including repeated/duplicate node references.
    /// - Reuses a single PROJ context for all WGS84 geodesic segment distances and at most one
    ///   `"EPSG:4326"` -> raster CRS transform across all vertices (skipping CRS transform
    ///   creation for `EPSG:4326` rasters).
    /// - Samples calibrated bilinear values at original vertices only; vertices outside the raster
    ///   footprint or touching raw NODATA cells yield `value: None` while preserving `node_id`,
    ///   `raster_xy`, and cumulative `distance_m`.
    /// - Carries the band's declared unit label once on [`WayProfile::unit_type`].
    /// - Returns [`GisError::InvalidInput`] for missing ways, unresolved node references, or
    ///   non-finite / out-of-range WGS84 coordinates, and [`GisError::Proj`] (or
    ///   [`GisError::InvalidInput`]) if coordinate projection fails or yields non-finite XY.
    pub fn profile_osm_way(
        &self,
        dataset: &OsmDataset,
        way_id: u64,
    ) -> Result<WayProfile, GisError> {
        let way = dataset
            .way(way_id)
            .ok_or_else(|| GisError::InvalidInput(format!("OSM way {way_id} not found")))?;

        let mut resolved = Vec::with_capacity(way.node_refs.len());
        for &node_id in &way.node_refs {
            let node = dataset.node(node_id).ok_or_else(|| {
                GisError::InvalidInput(format!(
                    "OSM way {way_id} references unresolved node {node_id}"
                ))
            })?;
            validate_wgs84_coord(way_id, node_id, node.coord)?;
            resolved.push((node_id, node.coord));
        }

        let unit_type = self.unit_type().map(str::to_owned);
        if resolved.is_empty() {
            return Ok(WayProfile {
                way_id,
                unit_type,
                samples: Vec::new(),
            });
        }

        let needs_transform = self.crs().epsg() != Some(4326);
        let proj_ctx = if needs_transform || resolved.len() >= 2 {
            Some(ProjContext::new()?)
        } else {
            None
        };
        let transform = match (&proj_ctx, needs_transform) {
            (Some(ctx), true) => Some(ctx.create_transform("EPSG:4326", self.crs_definition())?),
            _ => None,
        };

        let mut samples = Vec::with_capacity(resolved.len());
        let mut cumulative_distance_m = 0.0_f64;
        let mut prev_vertex: Option<(u64, LonLat)> = None;

        for (node_id, coord) in resolved {
            if let Some((prev_node_id, prev_coord)) = prev_vertex {
                let ctx = proj_ctx.as_ref().ok_or_else(|| {
                    GisError::InvalidInput("missing PROJ context for geodesic segment".into())
                })?;
                let seg_m = ctx.geodesic_wgs84(prev_coord, coord)?.distance_m;
                if !seg_m.is_finite() || seg_m < 0.0 {
                    return Err(GisError::InvalidInput(format!(
                        "invalid geodesic distance ({seg_m} m) between OSM nodes {prev_node_id} and {node_id} in way {way_id}"
                    )));
                }
                cumulative_distance_m += if seg_m == 0.0 { 0.0 } else { seg_m };
                if !cumulative_distance_m.is_finite() {
                    return Err(GisError::InvalidInput(format!(
                        "cumulative geodesic distance overflowed at OSM node {node_id} in way {way_id}"
                    )));
                }
            }

            let (x, y) = match &transform {
                Some(xf) => xf.forward_lonlat(coord)?,
                None => (coord.lon_deg, coord.lat_deg),
            };
            if !x.is_finite() || !y.is_finite() {
                return Err(GisError::InvalidInput(format!(
                    "projected raster coordinates for OSM node {node_id} in way {way_id} are non-finite ({x}, {y})"
                )));
            }

            let value = self.sample_bilinear(x, y);
            samples.push(WayProfileSample {
                node_id,
                distance_m: cumulative_distance_m,
                raster_xy: (x, y),
                value,
            });
            prev_vertex = Some((node_id, coord));
        }

        Ok(WayProfile {
            way_id,
            unit_type,
            samples,
        })
    }
}

fn validate_wgs84_coord(way_id: u64, node_id: u64, coord: LonLat) -> Result<(), GisError> {
    if !coord.lon_deg.is_finite() || !coord.lat_deg.is_finite() {
        return Err(GisError::InvalidInput(format!(
            "OSM node {node_id} in way {way_id} has non-finite WGS84 coordinates (lon={}, lat={})",
            coord.lon_deg, coord.lat_deg
        )));
    }
    if !(-180.0..=180.0).contains(&coord.lon_deg) || !(-90.0..=90.0).contains(&coord.lat_deg) {
        return Err(GisError::InvalidInput(format!(
            "OSM node {node_id} in way {way_id} has out-of-range WGS84 coordinates (lon={}, lat={})",
            coord.lon_deg, coord.lat_deg
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_wgs84_coord_accepts_bounds_and_rejects_invalid() {
        assert!(validate_wgs84_coord(1, 10, LonLat::new(-180.0, -90.0)).is_ok());
        assert!(validate_wgs84_coord(1, 10, LonLat::new(180.0, 90.0)).is_ok());
        assert!(validate_wgs84_coord(1, 10, LonLat::new(-121.7456103, 46.7799847)).is_ok());

        for bad in [
            LonLat::new(f64::NAN, 46.0),
            LonLat::new(-121.0, f64::NAN),
            LonLat::new(f64::INFINITY, 46.0),
            LonLat::new(-121.0, f64::NEG_INFINITY),
            LonLat::new(-180.0001, 0.0),
            LonLat::new(180.0001, 0.0),
            LonLat::new(0.0, -90.0001),
            LonLat::new(0.0, 90.0001),
        ] {
            assert!(
                matches!(
                    validate_wgs84_coord(1, 10, bad),
                    Err(GisError::InvalidInput(_))
                ),
                "expected InvalidInput for {bad:?}"
            );
        }
    }
}
