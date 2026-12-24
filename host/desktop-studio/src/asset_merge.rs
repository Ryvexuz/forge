//! Merges records, dependencies and provenance from one asset database into
//! another.
//!
//! Asset IDs are local to a database, so records are matched by URI: the target
//! assigns (or keeps) the ID for each URI, and dependency edges and provenance
//! follow that mapping. Provenance names parents by content hash, not by ID, so
//! it is copied unchanged.
//!
//! The generic merge only adds or updates. A source record replaces the content of a
//! target record with the same URI, source provenance replaces target
//! provenance, and target dependency edges are kept. A source record without
//! provenance leaves any target provenance in place.
//!
//! Workers with complete ancestry for specific outputs can opt into
//! [`merge_worker_assets`] with a snapshot from before the computation.
//!
//! This module only uses public workspace APIs so it can be compiled
//! standalone (zero `crate::` imports).

use std::collections::BTreeMap;

use asset_db::{AssetDb, AssetDbError, AssetId, AssetRecord};

/// Source asset ID to the ID of the same asset in the target.
pub type AssetIdMap = BTreeMap<AssetId, AssetId>;

/// Merges every record of `source` into `target` and returns the ID mapping.
///
/// Records are applied in source ID order, so equal inputs give equal results,
/// and merging the same source again changes nothing.
///
/// The merge is staged on a clone: on error `target` is left untouched. It fails
/// if a source edge would close a cycle with the edges already in `target`; the
/// IDs in that error are the ones the merge would have assigned.
pub fn merge_asset_db(target: &mut AssetDb, source: &AssetDb) -> Result<AssetIdMap, AssetDbError> {
    merge_worker_assets(target, source, None)
}

/// Publish a worker database. Pass `None` for the ordinary additive merge,
/// or `Some((base, outputs))` to replace exactly those worker IDs using the
/// target snapshot taken at dispatch. An empty selection publishes nothing.
/// In replacement mode the map includes selected records and the direct
/// inputs checked against the target by [`AssetDb::replace_derived_from`].
pub(crate) fn merge_worker_assets(
    target: &mut AssetDb,
    source: &AssetDb,
    replacement: Option<(&AssetDb, &[AssetId])>,
) -> Result<AssetIdMap, AssetDbError> {
    if let Some((base, outputs)) = replacement {
        return target.replace_derived_from(base, source, outputs);
    }

    let mut records: Vec<&AssetRecord> = source.records().collect();
    records.sort_unstable_by_key(|record| record.id);

    let mut staged = target.clone();
    let mut id_map = AssetIdMap::new();
    for record in &records {
        let id = staged.upsert(
            record.uri.clone(),
            record.kind,
            record.payload.as_ref().clone(),
            record.metadata.clone(),
        );
        if let Some(provenance) = source.provenance(record.id) {
            staged.set_provenance(id, provenance.clone())?;
        }
        id_map.insert(record.id, id);
    }

    // Edges go in after all records, since an edge may point at a later ID.
    for record in &records {
        for depends_on in source.dependencies(record.id) {
            staged.add_dependency(id_map[&record.id], id_map[&depends_on])?;
        }
    }

    *target = staged;
    Ok(id_map)
}
