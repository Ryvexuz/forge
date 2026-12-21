//! Cross-Studio `AssetDb` Lineage, Integrity & Portable Bundle Bridge (`IW6-H`).
//!
//! Standalone bridge over `asset_db` and `foundation::json` that:
//! 1. Builds a deterministic cross-studio lineage report (`build_lineage_report`) using
//!    `AssetDb::snapshot_packed_graph` and optional `asset_db::store_audit::verify_store_dir`,
//!    with canonical JSON and Graphviz DOT exporters.
//! 2. Exports and verifies/imports content-addressed portable bundles
//!    (`export_portable_bundle`, `verify_and_import_bundle`) with SHA-256 + FNV-1a verification,
//!    strict path-traversal and symlink rejection, and fail-closed tamper detection before
//!    mutating the destination `AssetDb`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use asset_db::store_audit::{StoreAuditReport, verify_store_dir};
use asset_db::{
    AssetDb, AssetDbError, AssetId, AssetKind, AssetRecord, PackedCsrGraph, ProvenanceRecord,
    Sha256Hasher, fnv1a_64, sha256_hex,
};
use foundation::hash::{FNV1A64_OFFSET, fnv1a64_update};
use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_canonical, to_json_pretty};

/// Schema identifier for canonical lineage reports.
pub const LINEAGE_REPORT_SCHEMA: &str = "broadsword.asset_lineage.v1";
/// Schema identifier for portable bundle manifests.
pub const PORTABLE_BUNDLE_SCHEMA: &str = "broadsword.portable_bundle.v1";
/// Manifest filename inside a portable bundle directory.
pub const BUNDLE_MANIFEST_FILE: &str = "bundle_manifest.json";
/// Content-addressed payload subdirectory inside a portable bundle directory.
pub const BUNDLE_PAYLOADS_DIR: &str = "payloads";
/// Relative artifact mirror subdirectory inside a portable bundle directory.
pub const BUNDLE_ARTIFACTS_DIR: &str = "artifacts";
/// Optional `asset-db` store snapshot subdirectory inside a portable bundle directory.
pub const BUNDLE_STORE_DIR: &str = "store";
/// Default metadata key naming an external artifact relative to `source_root`.
pub const DEFAULT_ARTIFACT_PATH_META_KEY: &str = "artifact_path";
/// Metadata key that explicitly declares an asset's owning studio.
pub const STUDIO_META_KEY: &str = "studio";

/// Maximum allowed size of `bundle_manifest.json` in bytes (16 MiB).
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;
/// Maximum allowed JSON nesting depth when parsing untrusted manifests.
pub const MAX_JSON_NESTING: usize = 32;
/// Maximum allowed number of assets in a single portable bundle.
pub const MAX_BUNDLE_ASSETS: usize = 100_000;
/// Maximum allowed number of referenced artifacts in a single portable bundle.
pub const MAX_BUNDLE_ARTIFACTS: usize = 100_000;
/// Maximum allowed size of a single payload or artifact file in bytes (1 GiB).
pub const MAX_SINGLE_FILE_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum allowed relative path length in bytes.
pub const MAX_RELATIVE_PATH_LEN: usize = 1024;
/// Maximum allowed `bundle_id` length in bytes.
pub const MAX_BUNDLE_ID_LEN: usize = 128;

const IO_CHUNK_BYTES: usize = 64 * 1024;
const MAX_URI_LEN: usize = 2048;
const MAX_LABEL_LEN: usize = 256;

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Errors returned by lineage reporting, bundle export, and bundle verification/import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetLineageError {
    InvalidInput(String),
    InvalidPath {
        path: String,
        reason: String,
    },
    SymlinkRejected {
        path: PathBuf,
        reason: String,
    },
    CycleDetected {
        nodes: Vec<AssetId>,
    },
    MissingAsset(AssetId),
    MissingArtifact {
        path: PathBuf,
    },
    MissingPayload {
        sha256: String,
    },
    HashMismatch {
        subject: String,
        expected: String,
        actual: String,
    },
    LengthMismatch {
        subject: String,
        expected: u64,
        actual: u64,
    },
    ManifestCorrupt(String),
    StoreAuditFailed(String),
    AssetDb(AssetDbError),
    Io {
        path: PathBuf,
        message: String,
    },
}

impl fmt::Display for AssetLineageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::InvalidPath { path, reason } => write!(f, "invalid path '{path}': {reason}"),
            Self::SymlinkRejected { path, reason } => {
                write!(f, "symlink rejected at {}: {reason}", path.display())
            }
            Self::CycleDetected { nodes } => {
                write!(f, "dependency cycle detected among {nodes:?}")
            }
            Self::MissingAsset(id) => write!(f, "missing asset {id:?}"),
            Self::MissingArtifact { path } => {
                write!(f, "missing referenced artifact {}", path.display())
            }
            Self::MissingPayload { sha256 } => write!(f, "missing bundle payload {sha256}"),
            Self::HashMismatch {
                subject,
                expected,
                actual,
            } => write!(
                f,
                "hash mismatch for '{subject}': expected {expected}, got {actual}"
            ),
            Self::LengthMismatch {
                subject,
                expected,
                actual,
            } => write!(
                f,
                "length mismatch for '{subject}': expected {expected} bytes, got {actual}"
            ),
            Self::ManifestCorrupt(msg) => write!(f, "corrupt bundle manifest: {msg}"),
            Self::StoreAuditFailed(msg) => write!(f, "store audit failed: {msg}"),
            Self::AssetDb(err) => write!(f, "asset-db error: {err}"),
            Self::Io { path, message } => write!(f, "I/O error at {}: {message}", path.display()),
        }
    }
}

impl std::error::Error for AssetLineageError {}

impl From<AssetDbError> for AssetLineageError {
    fn from(value: AssetDbError) -> Self {
        Self::AssetDb(value)
    }
}

/// Serializable summary of an asset's [`ProvenanceRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageProvenance {
    pub creator_tool: String,
    pub creator_version: String,
    pub transform_id: String,
    pub parent_hashes: Vec<String>,
    pub params: BTreeMap<String, String>,
    pub timestamp_unix_ms: u128,
}

impl LineageProvenance {
    fn from_record(prov: &ProvenanceRecord) -> Self {
        let mut parent_hashes = prov.parent_hashes.clone();
        parent_hashes.sort();
        Self {
            creator_tool: prov.creator_tool.clone(),
            creator_version: prov.creator_version.clone(),
            transform_id: prov.transform_id.clone(),
            parent_hashes,
            params: prov.params.clone(),
            timestamp_unix_ms: prov.timestamp_unix_ms,
        }
    }

    fn to_record(&self) -> ProvenanceRecord {
        ProvenanceRecord {
            creator_tool: self.creator_tool.clone(),
            creator_version: self.creator_version.clone(),
            parent_hashes: self.parent_hashes.clone(),
            params: self.params.clone(),
            transform_id: self.transform_id.clone(),
            timestamp_unix_ms: self.timestamp_unix_ms,
        }
    }

    fn to_json_value(&self) -> JsonValue {
        let mut obj = BTreeMap::new();
        obj.insert(
            "creator_tool".to_owned(),
            JsonValue::String(self.creator_tool.clone()),
        );
        obj.insert(
            "creator_version".to_owned(),
            JsonValue::String(self.creator_version.clone()),
        );
        obj.insert(
            "parent_hashes".to_owned(),
            JsonValue::Array(
                self.parent_hashes
                    .iter()
                    .cloned()
                    .map(JsonValue::String)
                    .collect(),
            ),
        );
        obj.insert("params".to_owned(), string_map_to_json(&self.params));
        obj.insert(
            "timestamp_unix_ms".to_owned(),
            JsonValue::String(self.timestamp_unix_ms.to_string()),
        );
        obj.insert(
            "transform_id".to_owned(),
            JsonValue::String(self.transform_id.clone()),
        );
        JsonValue::Object(obj)
    }

    fn from_json_value(val: &JsonValue) -> Result<Self, AssetLineageError> {
        let obj = expect_object(val, "provenance")?;
        let creator_tool = get_non_empty_safe_string(obj, "creator_tool", MAX_LABEL_LEN)?;
        let creator_version = get_safe_string(obj, "creator_version", MAX_LABEL_LEN, false)?;
        let transform_id = get_non_empty_safe_string(obj, "transform_id", MAX_LABEL_LEN)?;
        let ts_raw = get_non_empty_safe_string(obj, "timestamp_unix_ms", 64)?;
        let timestamp_unix_ms = ts_raw.parse::<u128>().map_err(|_| {
            AssetLineageError::ManifestCorrupt(format!("invalid timestamp_unix_ms '{ts_raw}'"))
        })?;
        let parent_arr = expect_array(
            obj.get("parent_hashes").ok_or_else(|| {
                AssetLineageError::ManifestCorrupt("provenance missing 'parent_hashes'".to_owned())
            })?,
            "provenance.parent_hashes",
        )?;
        let mut parent_hashes = Vec::with_capacity(parent_arr.len());
        for entry in parent_arr {
            let s = entry.as_str().ok_or_else(|| {
                AssetLineageError::ManifestCorrupt(
                    "provenance.parent_hashes entries must be strings".to_owned(),
                )
            })?;
            validate_sha256_hex(s, "provenance.parent_hashes")?;
            parent_hashes.push(s.to_owned());
        }
        let params = get_string_map(obj, "params")?;
        Ok(Self {
            creator_tool,
            creator_version,
            transform_id,
            parent_hashes,
            params,
            timestamp_unix_ms,
        })
    }
}

/// A single asset node in an [`AssetLineageReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageNode {
    pub id: AssetId,
    pub uri: String,
    pub kind: AssetKind,
    pub studio: String,
    pub version: u64,
    pub fnv64_hex: String,
    pub sha256_hex: String,
    pub payload_len: u64,
    pub metadata: BTreeMap<String, String>,
    pub provenance: Option<LineageProvenance>,
    /// IDs of upstream assets that this asset depends on.
    pub dependency_ids: Vec<AssetId>,
    /// IDs of downstream assets that depend on this asset.
    pub dependent_ids: Vec<AssetId>,
    /// Longest path length from any root (`None` when the node is in/blocked by a cycle).
    pub topo_depth: Option<usize>,
    /// True when `dependency_ids` is empty.
    pub is_root: bool,
    /// True when `dependent_ids` is empty.
    pub is_leaf: bool,
}

/// A directed dependency edge (`from_id` depends on `to_id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineageEdge {
    pub from_id: AssetId,
    pub from_uri: String,
    pub to_id: AssetId,
    pub to_uri: String,
}

/// Serializable snapshot of [`StoreAuditReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreAuditSummary {
    pub schema: String,
    pub asset_count: usize,
    pub referenced_blobs: usize,
    pub missing_blobs: Vec<String>,
    pub corrupt_blobs: Vec<String>,
    pub orphan_blobs: Vec<String>,
    pub stale_temp_files: Vec<String>,
    pub manifest_sha256: String,
    pub manifest_valid: bool,
    pub is_clean: bool,
    pub issues: Vec<String>,
}

impl StoreAuditSummary {
    fn from_audit(report: StoreAuditReport) -> Self {
        let is_clean = report.is_clean();
        Self {
            schema: report.schema,
            asset_count: report.asset_count,
            referenced_blobs: report.referenced_blobs,
            missing_blobs: report.missing_blobs,
            corrupt_blobs: report.corrupt_blobs,
            orphan_blobs: report.orphan_blobs,
            stale_temp_files: report.stale_temp_files,
            manifest_sha256: report.manifest_sha256,
            manifest_valid: report.manifest_valid,
            is_clean,
            issues: report.issues,
        }
    }

    fn to_json_value(&self) -> Result<JsonValue, AssetLineageError> {
        let mut obj = BTreeMap::new();
        obj.insert(
            "asset_count".to_owned(),
            usize_to_json(self.asset_count, "store_audit.asset_count")?,
        );
        obj.insert(
            "corrupt_blobs".to_owned(),
            string_vec_to_json(&self.corrupt_blobs),
        );
        obj.insert("is_clean".to_owned(), JsonValue::Bool(self.is_clean));
        obj.insert("issues".to_owned(), string_vec_to_json(&self.issues));
        obj.insert(
            "manifest_sha256".to_owned(),
            JsonValue::String(self.manifest_sha256.clone()),
        );
        obj.insert(
            "manifest_valid".to_owned(),
            JsonValue::Bool(self.manifest_valid),
        );
        obj.insert(
            "missing_blobs".to_owned(),
            string_vec_to_json(&self.missing_blobs),
        );
        obj.insert(
            "orphan_blobs".to_owned(),
            string_vec_to_json(&self.orphan_blobs),
        );
        obj.insert(
            "referenced_blobs".to_owned(),
            usize_to_json(self.referenced_blobs, "store_audit.referenced_blobs")?,
        );
        obj.insert("schema".to_owned(), JsonValue::String(self.schema.clone()));
        obj.insert(
            "stale_temp_files".to_owned(),
            string_vec_to_json(&self.stale_temp_files),
        );
        Ok(JsonValue::Object(obj))
    }
}

/// Complete cross-studio lineage and optional store-integrity report for an [`AssetDb`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetLineageReport {
    pub schema: String,
    pub asset_count: usize,
    pub edge_count: usize,
    pub nodes: Vec<LineageNode>,
    pub edges: Vec<LineageEdge>,
    /// Deterministic topological order (upstream dependencies before downstream dependents).
    /// Empty when `has_cycle` is `true`.
    pub topological_order: Vec<AssetId>,
    /// Upstream source assets with zero dependencies.
    pub roots: Vec<AssetId>,
    /// Terminal assets with zero dependents.
    pub leaves: Vec<AssetId>,
    /// True if Kahn traversal detected a cycle.
    pub has_cycle: bool,
    /// Sorted IDs of nodes blocked by a cycle.
    pub cycle_nodes: Vec<AssetId>,
    /// Asset count grouped by resolved studio name.
    pub studio_counts: BTreeMap<String, usize>,
    /// Asset count grouped by `AssetKind::as_str()`.
    pub kind_counts: BTreeMap<String, usize>,
    /// Result of `asset_db::store_audit::verify_store_dir`, when `store_dir` was supplied.
    pub store_audit: Option<StoreAuditSummary>,
    /// SHA-256 of the canonical report JSON without `graph_sha256`.
    pub graph_sha256: String,
}

impl AssetLineageReport {
    /// Convert the lineage report to a deterministic [`JsonValue`].
    pub fn to_json_value(&self) -> Result<JsonValue, AssetLineageError> {
        let mut obj = self.body_json_map()?;
        obj.insert(
            "graph_sha256".to_owned(),
            JsonValue::String(self.graph_sha256.clone()),
        );
        Ok(JsonValue::Object(obj))
    }

    fn body_json_map(&self) -> Result<BTreeMap<String, JsonValue>, AssetLineageError> {
        let mut obj = BTreeMap::new();
        obj.insert(
            "asset_count".to_owned(),
            usize_to_json(self.asset_count, "asset_count")?,
        );
        obj.insert("cycle_nodes".to_owned(), ids_to_json(&self.cycle_nodes)?);
        obj.insert(
            "edge_count".to_owned(),
            usize_to_json(self.edge_count, "edge_count")?,
        );

        let mut edges_arr = Vec::with_capacity(self.edges.len());
        for edge in &self.edges {
            let mut e = BTreeMap::new();
            e.insert("from_id".to_owned(), u64_to_json(edge.from_id.0, "from_id")?);
            e.insert("from_uri".to_owned(), JsonValue::String(edge.from_uri.clone()));
            e.insert("to_id".to_owned(), u64_to_json(edge.to_id.0, "to_id")?);
            e.insert("to_uri".to_owned(), JsonValue::String(edge.to_uri.clone()));
            edges_arr.push(JsonValue::Object(e));
        }
        obj.insert("edges".to_owned(), JsonValue::Array(edges_arr));
        obj.insert("has_cycle".to_owned(), JsonValue::Bool(self.has_cycle));
        obj.insert("kind_counts".to_owned(), count_map_to_json(&self.kind_counts)?);
        obj.insert("leaves".to_owned(), ids_to_json(&self.leaves)?);

        let mut nodes_arr = Vec::with_capacity(self.nodes.len());
        for node in &self.nodes {
            let mut n = BTreeMap::new();
            n.insert(
                "dependency_ids".to_owned(),
                ids_to_json(&node.dependency_ids)?,
            );
            n.insert(
                "dependent_ids".to_owned(),
                ids_to_json(&node.dependent_ids)?,
            );
            n.insert("fnv64_hex".to_owned(), JsonValue::String(node.fnv64_hex.clone()));
            n.insert("id".to_owned(), u64_to_json(node.id.0, "node.id")?);
            n.insert("is_leaf".to_owned(), JsonValue::Bool(node.is_leaf));
            n.insert("is_root".to_owned(), JsonValue::Bool(node.is_root));
            n.insert(
                "kind".to_owned(),
                JsonValue::String(node.kind.as_str().to_owned()),
            );
            n.insert("metadata".to_owned(), string_map_to_json(&node.metadata));
            n.insert(
                "payload_len".to_owned(),
                u64_to_json(node.payload_len, "node.payload_len")?,
            );
            n.insert(
                "provenance".to_owned(),
                node.provenance
                    .as_ref()
                    .map_or(JsonValue::Null, LineageProvenance::to_json_value),
            );
            n.insert(
                "sha256_hex".to_owned(),
                JsonValue::String(node.sha256_hex.clone()),
            );
            n.insert("studio".to_owned(), JsonValue::String(node.studio.clone()));
            n.insert(
                "topo_depth".to_owned(),
                match node.topo_depth {
                    Some(depth) => usize_to_json(depth, "node.topo_depth")?,
                    None => JsonValue::Null,
                },
            );
            n.insert("uri".to_owned(), JsonValue::String(node.uri.clone()));
            n.insert("version".to_owned(), u64_to_json(node.version, "node.version")?);
            nodes_arr.push(JsonValue::Object(n));
        }
        obj.insert("nodes".to_owned(), JsonValue::Array(nodes_arr));
        obj.insert("roots".to_owned(), ids_to_json(&self.roots)?);
        obj.insert("schema".to_owned(), JsonValue::String(self.schema.clone()));
        obj.insert(
            "store_audit".to_owned(),
            match &self.store_audit {
                Some(audit) => audit.to_json_value()?,
                None => JsonValue::Null,
            },
        );
        obj.insert(
            "studio_counts".to_owned(),
            count_map_to_json(&self.studio_counts)?,
        );
        obj.insert(
            "topological_order".to_owned(),
            ids_to_json(&self.topological_order)?,
        );
        Ok(obj)
    }

    /// Export deterministic canonical compact JSON.
    pub fn to_canonical_json(&self) -> Result<String, AssetLineageError> {
        let val = self.to_json_value()?;
        to_json_canonical(&val).map_err(|e| AssetLineageError::InvalidInput(e.to_string()))
    }

    /// Export deterministic 2-space pretty JSON.
    pub fn to_pretty_json(&self) -> Result<String, AssetLineageError> {
        let val = self.to_json_value()?;
        to_json_pretty(&val).map_err(|e| AssetLineageError::InvalidInput(e.to_string()))
    }

    /// Export deterministic Graphviz DOT grouped by studio cluster.
    ///
    /// Edges point in dataflow direction (`dependency -> dependent`), so root sources
    /// appear on the left and terminal leaves on the right under `rankdir=LR`.
    #[must_use]
    pub fn to_dot(&self) -> String {
        let mut out = String::new();
        out.push_str("digraph broadsword_asset_lineage {\n");
        out.push_str("  rankdir=LR;\n");
        out.push_str("  node [shape=box];\n");

        let mut by_studio: BTreeMap<&str, Vec<&LineageNode>> = BTreeMap::new();
        for node in &self.nodes {
            by_studio.entry(node.studio.as_str()).or_default().push(node);
        }

        for (studio, studio_nodes) in by_studio {
            let cluster_id = sanitize_dot_ident(studio);
            let studio_label = escape_dot_string(studio);
            out.push_str(&format!("  subgraph cluster_{cluster_id} {{\n"));
            out.push_str(&format!("    label=\"{studio_label}\";\n"));
            for node in studio_nodes {
                let short_sha = node.sha256_hex.get(..8).unwrap_or(node.sha256_hex.as_str());
                let raw_label = format!(
                    "{}\n({} v{})\nsha256:{}",
                    node.uri,
                    node.kind.as_str(),
                    node.version,
                    short_sha
                );
                let escaped_label = escape_dot_string(&raw_label);
                let shape = if node.is_root && node.is_leaf {
                    "box"
                } else if node.is_root {
                    "ellipse"
                } else if node.is_leaf {
                    "doubleoctagon"
                } else {
                    "box"
                };
                out.push_str(&format!(
                    "    n{} [label=\"{escaped_label}\", shape={shape}];\n",
                    node.id.0
                ));
            }
            out.push_str("  }\n");
        }

        // Dataflow edges sorted by (to_id, from_id) for deterministic DOT output.
        let mut sorted_edges: Vec<&LineageEdge> = self.edges.iter().collect();
        sorted_edges.sort_by_key(|e| (e.to_id, e.from_id));
        for edge in sorted_edges {
            out.push_str(&format!(
                "  n{} -> n{} [label=\"feeds\"];\n",
                edge.to_id.0, edge.from_id.0
            ));
        }
        out.push_str("}\n");
        out
    }
}

/// Configuration for [`export_portable_bundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleExportSpec {
    pub bundle_id: String,
    pub include_store_snapshot: bool,
    pub include_provenance: bool,
    pub include_payloads: bool,
    pub verify_source_hashes: bool,
    /// Asset metadata keys whose values are treated as relative artifact paths under `source_root`.
    pub artifact_meta_keys: Vec<String>,
    /// Additional explicit relative artifact paths under `source_root` to include in the bundle.
    pub extra_artifacts: Vec<String>,
    /// Optional subset of asset IDs to export (`None` exports the entire `AssetDb`).
    pub root_asset_ids: Option<Vec<AssetId>>,
    /// When `root_asset_ids` is `Some`, also include transitive upstream dependencies.
    pub include_transitive_dependencies: bool,
    pub description: Option<String>,
}

impl Default for BundleExportSpec {
    fn default() -> Self {
        Self {
            bundle_id: "portable-bundle".to_owned(),
            include_store_snapshot: true,
            include_provenance: true,
            include_payloads: true,
            verify_source_hashes: true,
            artifact_meta_keys: vec![DEFAULT_ARTIFACT_PATH_META_KEY.to_owned()],
            extra_artifacts: Vec::new(),
            root_asset_ids: None,
            include_transitive_dependencies: true,
            description: None,
        }
    }
}

/// Asset record entry stored in `bundle_manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleAssetEntry {
    pub id: AssetId,
    pub uri: String,
    pub kind: AssetKind,
    pub studio: String,
    pub version: u64,
    pub fnv64_hex: String,
    pub sha256_hex: String,
    pub payload_len: u64,
    pub payload_rel_path: String,
    pub metadata: BTreeMap<String, String>,
    pub provenance: Option<LineageProvenance>,
}

/// Directed dependency edge entry (`from_id` depends on `to_id`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleDependencyEdge {
    pub from_id: AssetId,
    pub to_id: AssetId,
}

/// External file artifact entry stored in `bundle_manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleArtifactEntry {
    pub relative_path: String,
    pub bundle_rel_path: String,
    pub sha256_hex: String,
    pub fnv64_hex: String,
    pub len: u64,
    pub asset_ids: Vec<AssetId>,
}

/// Self-verifying manifest for a portable cross-studio asset bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortableBundleManifest {
    pub schema: String,
    pub bundle_id: String,
    pub description: Option<String>,
    pub has_store_snapshot: bool,
    pub assets: Vec<BundleAssetEntry>,
    pub dependencies: Vec<BundleDependencyEdge>,
    pub artifacts: Vec<BundleArtifactEntry>,
    /// SHA-256 of the canonical JSON manifest object excluding `manifest_sha256`.
    pub manifest_sha256: String,
}

impl PortableBundleManifest {
    fn body_json_map(&self) -> Result<BTreeMap<String, JsonValue>, AssetLineageError> {
        let mut obj = BTreeMap::new();

        let mut artifacts_arr = Vec::with_capacity(self.artifacts.len());
        for art in &self.artifacts {
            let mut a = BTreeMap::new();
            a.insert("asset_ids".to_owned(), ids_to_json(&art.asset_ids)?);
            a.insert(
                "bundle_rel_path".to_owned(),
                JsonValue::String(art.bundle_rel_path.clone()),
            );
            a.insert("fnv64_hex".to_owned(), JsonValue::String(art.fnv64_hex.clone()));
            a.insert("len".to_owned(), u64_to_json(art.len, "artifact.len")?);
            a.insert(
                "relative_path".to_owned(),
                JsonValue::String(art.relative_path.clone()),
            );
            a.insert(
                "sha256_hex".to_owned(),
                JsonValue::String(art.sha256_hex.clone()),
            );
            artifacts_arr.push(JsonValue::Object(a));
        }
        obj.insert("artifacts".to_owned(), JsonValue::Array(artifacts_arr));

        let mut assets_arr = Vec::with_capacity(self.assets.len());
        for asset in &self.assets {
            let mut a = BTreeMap::new();
            a.insert("fnv64_hex".to_owned(), JsonValue::String(asset.fnv64_hex.clone()));
            a.insert("id".to_owned(), u64_to_json(asset.id.0, "asset.id")?);
            a.insert(
                "kind".to_owned(),
                JsonValue::String(asset.kind.as_str().to_owned()),
            );
            a.insert("metadata".to_owned(), string_map_to_json(&asset.metadata));
            a.insert(
                "payload_len".to_owned(),
                u64_to_json(asset.payload_len, "asset.payload_len")?,
            );
            a.insert(
                "payload_rel_path".to_owned(),
                JsonValue::String(asset.payload_rel_path.clone()),
            );
            a.insert(
                "provenance".to_owned(),
                asset
                    .provenance
                    .as_ref()
                    .map_or(JsonValue::Null, LineageProvenance::to_json_value),
            );
            a.insert(
                "sha256_hex".to_owned(),
                JsonValue::String(asset.sha256_hex.clone()),
            );
            a.insert("studio".to_owned(), JsonValue::String(asset.studio.clone()));
            a.insert("uri".to_owned(), JsonValue::String(asset.uri.clone()));
            a.insert("version".to_owned(), u64_to_json(asset.version, "asset.version")?);
            assets_arr.push(JsonValue::Object(a));
        }
        obj.insert("assets".to_owned(), JsonValue::Array(assets_arr));
        obj.insert("bundle_id".to_owned(), JsonValue::String(self.bundle_id.clone()));

        let mut deps_arr = Vec::with_capacity(self.dependencies.len());
        for edge in &self.dependencies {
            let mut d = BTreeMap::new();
            d.insert("from_id".to_owned(), u64_to_json(edge.from_id.0, "dep.from_id")?);
            d.insert("to_id".to_owned(), u64_to_json(edge.to_id.0, "dep.to_id")?);
            deps_arr.push(JsonValue::Object(d));
        }
        obj.insert("dependencies".to_owned(), JsonValue::Array(deps_arr));
        obj.insert(
            "description".to_owned(),
            match &self.description {
                Some(desc) => JsonValue::String(desc.clone()),
                None => JsonValue::Null,
            },
        );
        obj.insert(
            "has_store_snapshot".to_owned(),
            JsonValue::Bool(self.has_store_snapshot),
        );
        obj.insert("schema".to_owned(), JsonValue::String(self.schema.clone()));
        Ok(obj)
    }

    /// Serialize to deterministic canonical compact JSON.
    pub fn to_canonical_json(&self) -> Result<String, AssetLineageError> {
        let mut obj = self.body_json_map()?;
        obj.insert(
            "manifest_sha256".to_owned(),
            JsonValue::String(self.manifest_sha256.clone()),
        );
        to_json_canonical(&JsonValue::Object(obj))
            .map_err(|e| AssetLineageError::InvalidInput(e.to_string()))
    }

    /// Serialize to deterministic 2-space pretty JSON.
    pub fn to_pretty_json(&self) -> Result<String, AssetLineageError> {
        let mut obj = self.body_json_map()?;
        obj.insert(
            "manifest_sha256".to_owned(),
            JsonValue::String(self.manifest_sha256.clone()),
        );
        to_json_pretty(&JsonValue::Object(obj))
            .map_err(|e| AssetLineageError::InvalidInput(e.to_string()))
    }

    fn parse_and_verify(json_text: &str) -> Result<Self, AssetLineageError> {
        if json_text.len() > MAX_MANIFEST_BYTES {
            return Err(AssetLineageError::ManifestCorrupt(format!(
                "manifest exceeds {MAX_MANIFEST_BYTES} bytes"
            )));
        }
        let parsed = parse_json_with_options(
            json_text,
            JsonOptions::strict(MAX_MANIFEST_BYTES, MAX_JSON_NESTING),
        )
        .map_err(|e| AssetLineageError::ManifestCorrupt(e.to_string()))?;

        let mut root_obj = expect_object(&parsed, "manifest")?.clone();
        let claimed_sha = root_obj
            .remove("manifest_sha256")
            .ok_or_else(|| {
                AssetLineageError::ManifestCorrupt("missing 'manifest_sha256'".to_owned())
            })?
            .as_str()
            .ok_or_else(|| {
                AssetLineageError::ManifestCorrupt("'manifest_sha256' must be a string".to_owned())
            })?
            .to_owned();
        validate_sha256_hex(&claimed_sha, "manifest_sha256")?;

        let body_canonical = to_json_canonical(&JsonValue::Object(root_obj.clone()))
            .map_err(|e| AssetLineageError::ManifestCorrupt(e.to_string()))?;
        let actual_sha = sha256_hex(body_canonical.as_bytes());
        if actual_sha != claimed_sha {
            return Err(AssetLineageError::HashMismatch {
                subject: BUNDLE_MANIFEST_FILE.to_owned(),
                expected: claimed_sha,
                actual: actual_sha,
            });
        }

        let schema = get_non_empty_safe_string(&root_obj, "schema", 128)?;
        if schema != PORTABLE_BUNDLE_SCHEMA {
            return Err(AssetLineageError::ManifestCorrupt(format!(
                "unsupported bundle schema '{schema}'"
            )));
        }
        let bundle_id = get_non_empty_safe_string(&root_obj, "bundle_id", MAX_BUNDLE_ID_LEN)?;
        validate_bundle_id(&bundle_id)?;

        let description = match root_obj.get("description") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::String(s)) => {
                validate_no_nul(s, "description")?;
                Some(s.clone())
            }
            Some(_) => {
                return Err(AssetLineageError::ManifestCorrupt(
                    "'description' must be a string or null".to_owned(),
                ));
            }
        };

        let has_store_snapshot = root_obj
            .get("has_store_snapshot")
            .and_then(JsonValue::as_bool)
            .ok_or_else(|| {
                AssetLineageError::ManifestCorrupt(
                    "missing or invalid boolean 'has_store_snapshot'".to_owned(),
                )
            })?;

        let assets_arr = expect_array(
            root_obj
                .get("assets")
                .ok_or_else(|| AssetLineageError::ManifestCorrupt("missing 'assets'".to_owned()))?,
            "assets",
        )?;
        if assets_arr.len() > MAX_BUNDLE_ASSETS {
            return Err(AssetLineageError::ManifestCorrupt(format!(
                "asset count {} exceeds limit {MAX_BUNDLE_ASSETS}",
                assets_arr.len()
            )));
        }

        let mut assets = Vec::with_capacity(assets_arr.len());
        let mut seen_ids = BTreeSet::new();
        let mut seen_uris = BTreeSet::new();
        for (idx, val) in assets_arr.iter().enumerate() {
            let entry = parse_asset_entry(val, idx)?;
            if !seen_ids.insert(entry.id) {
                return Err(AssetLineageError::ManifestCorrupt(format!(
                    "duplicate asset id {}",
                    entry.id.0
                )));
            }
            if !seen_uris.insert(entry.uri.clone()) {
                return Err(AssetLineageError::ManifestCorrupt(format!(
                    "duplicate asset uri '{}'",
                    entry.uri
                )));
            }
            assets.push(entry);
        }

        let deps_arr = expect_array(
            root_obj.get("dependencies").ok_or_else(|| {
                AssetLineageError::ManifestCorrupt("missing 'dependencies'".to_owned())
            })?,
            "dependencies",
        )?;
        let mut dependencies = Vec::with_capacity(deps_arr.len());
        let mut edge_set = BTreeSet::new();
        for (idx, val) in deps_arr.iter().enumerate() {
            let d = expect_object(val, &format!("dependencies[{idx}]"))?;
            let from_id = AssetId(get_positive_u64(d, "from_id")?);
            let to_id = AssetId(get_positive_u64(d, "to_id")?);
            if !seen_ids.contains(&from_id) {
                return Err(AssetLineageError::ManifestCorrupt(format!(
                    "dependency from_id {} does not exist in bundle assets",
                    from_id.0
                )));
            }
            if !seen_ids.contains(&to_id) {
                return Err(AssetLineageError::ManifestCorrupt(format!(
                    "dependency to_id {} does not exist in bundle assets",
                    to_id.0
                )));
            }
            if from_id == to_id {
                return Err(AssetLineageError::CycleDetected {
                    nodes: vec![from_id],
                });
            }
            if edge_set.insert((from_id, to_id)) {
                dependencies.push(BundleDependencyEdge { from_id, to_id });
            }
        }

        // Fail closed on cyclic graphs before touching disk or AssetDb.
        let mut adj: BTreeMap<AssetId, Vec<AssetId>> =
            seen_ids.iter().map(|&id| (id, Vec::new())).collect();
        for edge in &dependencies {
            adj.entry(edge.from_id).or_default().push(edge.to_id);
        }
        let topo = compute_kahn_topo(&seen_ids, &adj);
        if !topo.cycle_nodes.is_empty() {
            return Err(AssetLineageError::CycleDetected {
                nodes: topo.cycle_nodes,
            });
        }

        let arts_arr = expect_array(
            root_obj.get("artifacts").ok_or_else(|| {
                AssetLineageError::ManifestCorrupt("missing 'artifacts'".to_owned())
            })?,
            "artifacts",
        )?;
        if arts_arr.len() > MAX_BUNDLE_ARTIFACTS {
            return Err(AssetLineageError::ManifestCorrupt(format!(
                "artifact count {} exceeds limit {MAX_BUNDLE_ARTIFACTS}",
                arts_arr.len()
            )));
        }
        let mut artifacts = Vec::with_capacity(arts_arr.len());
        let mut seen_art_paths = BTreeSet::new();
        for (idx, val) in arts_arr.iter().enumerate() {
            let art = parse_artifact_entry(val, idx, &seen_ids)?;
            if !seen_art_paths.insert(art.relative_path.clone()) {
                return Err(AssetLineageError::ManifestCorrupt(format!(
                    "duplicate artifact path '{}'",
                    art.relative_path
                )));
            }
            artifacts.push(art);
        }

        Ok(Self {
            schema,
            bundle_id,
            description,
            has_store_snapshot,
            assets,
            dependencies,
            artifacts,
            manifest_sha256: claimed_sha,
        })
    }
}

/// Summary returned by [`verify_and_import_bundle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleImportReport {
    pub bundle_id: String,
    pub schema: String,
    pub manifest_sha256: String,
    pub imported_asset_count: usize,
    pub imported_edge_count: usize,
    pub imported_artifact_count: usize,
    pub bytes_copied: u64,
    /// Mapping from bundle `AssetId` to destination `AssetDb`'s assigned `AssetId`.
    pub id_map: BTreeMap<AssetId, AssetId>,
    /// Verified relative artifact paths copied into `dest_root`.
    pub imported_artifacts: Vec<String>,
    /// Store audit summary when the bundle included an `asset-db` store snapshot.
    pub store_audit: Option<StoreAuditSummary>,
}

/// Resolve a deterministic studio label for an asset record.
#[must_use]
pub fn classify_studio(record: &AssetRecord) -> String {
    if let Some(raw) = record.metadata.get(STUDIO_META_KEY) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !trimmed.bytes().any(is_control_byte) && trimmed.len() <= 64 {
            return trimmed.to_ascii_lowercase();
        }
    }
    if let Some((scheme, _)) = record.uri.split_once("://") {
        let normalized = scheme.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "cad" | "brep" | "cam" => return "cad".to_owned(),
            "eda" | "pcb" => return "eda".to_owned(),
            "gis" | "geo" => return "gis".to_owned(),
            "sim" | "fem" | "cfd" | "block" => return "sim".to_owned(),
            "dcc" | "rig" | "anim" | "model" => return "dcc".to_owned(),
            "game" | "level" | "scene" => return "game".to_owned(),
            "daw" | "audio" | "dsp" => return "audio".to_owned(),
            "image" | "texture" | "textures" | "raster" => return "image".to_owned(),
            "media" | "nle" | "comp" => return "media".to_owned(),
            "dev" | "code" | "script" => return "dev".to_owned(),
            "physics" | "crash" => return "physics".to_owned(),
            "render" | "mat" | "material" => return "render".to_owned(),
            other if !other.is_empty() && !other.bytes().any(is_control_byte) => {
                return other.chars().take(32).collect();
            }
            _ => {}
        }
    }
    match record.kind {
        AssetKind::BrepPart => "cad",
        AssetKind::Texture => "image",
        AssetKind::Audio => "audio",
        AssetKind::Script => "dev",
        AssetKind::Scene => "dcc",
        AssetKind::Mesh => "model",
        AssetKind::Material => "render",
        AssetKind::Generic => "core",
    }
    .to_owned()
}

/// Validate a portable relative path (POSIX `/` separators only).
///
/// Rejects empty paths, paths over [`MAX_RELATIVE_PATH_LEN`] bytes, ASCII control
/// characters, backslashes, leading `/`, Windows drive prefixes (`C:...`), `:` in
/// segments, empty segments (`//` or trailing `/`), `.`, and `..`.
pub fn validate_relative_path(raw: &str) -> Result<PathBuf, AssetLineageError> {
    let err = |reason: &str| AssetLineageError::InvalidPath {
        path: raw.to_owned(),
        reason: reason.to_owned(),
    };
    if raw.is_empty() {
        return Err(err("path must not be empty"));
    }
    if raw.len() > MAX_RELATIVE_PATH_LEN {
        return Err(err("path exceeds maximum length"));
    }
    if raw.bytes().any(is_control_byte) {
        return Err(err("path contains control characters"));
    }
    if raw.contains('\\') {
        return Err(err("backslashes are forbidden in portable paths"));
    }
    if raw.starts_with('/') {
        return Err(err("absolute paths are forbidden"));
    }
    if raw.contains(':') {
        return Err(err("colons/drive prefixes are forbidden in portable paths"));
    }

    let mut normalized = PathBuf::new();
    for segment in raw.split('/') {
        if segment.is_empty() {
            return Err(err("empty path segment"));
        }
        if segment == "." || segment == ".." {
            return Err(err("path traversal segments '.' and '..' are forbidden"));
        }
        normalized.push(segment);
    }

    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(err("absolute paths are forbidden"));
    }
    let mut saw_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => saw_normal = true,
            Component::CurDir | Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(err("non-normal path component is forbidden"));
            }
        }
    }
    if !saw_normal {
        return Err(err("path contains no normal components"));
    }
    Ok(normalized)
}

/// Traverse all assets and dependency edges in `db`, compute deterministic topological
/// ordering, roots, leaves, cycle status, studio/kind summaries, and optionally audit
/// `store_dir` using `asset_db::store_audit::verify_store_dir`.
pub fn build_lineage_report(
    db: &AssetDb,
    store_dir: Option<&Path>,
) -> Result<AssetLineageReport, AssetLineageError> {
    let store_audit = match store_dir {
        Some(dir) => {
            validate_dir_arg(dir, "store_dir")?;
            let audit = verify_store_dir(dir)?;
            Some(StoreAuditSummary::from_audit(audit))
        }
        None => None,
    };

    let packed = db.snapshot_packed_graph();
    let mut records_by_id: BTreeMap<AssetId, &AssetRecord> = BTreeMap::new();
    for rec in db.records() {
        records_by_id.insert(rec.id, rec);
    }

    let all_ids: BTreeSet<AssetId> = records_by_id.keys().copied().collect();
    let mut deps_by_id: BTreeMap<AssetId, Vec<AssetId>> = BTreeMap::new();
    let mut dependents_by_id: BTreeMap<AssetId, Vec<AssetId>> = BTreeMap::new();
    for &id in &all_ids {
        let mut deps = packed.dependencies(id);
        deps.sort_unstable();
        deps.dedup();
        let mut dependents = packed.dependents(id);
        dependents.sort_unstable();
        dependents.dedup();
        deps_by_id.insert(id, deps);
        dependents_by_id.insert(id, dependents);
    }

    let topo = compute_kahn_topo(&all_ids, &deps_by_id);
    let has_cycle = !topo.cycle_nodes.is_empty();

    let mut nodes = Vec::with_capacity(records_by_id.len());
    let mut edges = Vec::new();
    let mut roots = Vec::new();
    let mut leaves = Vec::new();
    let mut studio_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut kind_counts: BTreeMap<String, usize> = BTreeMap::new();

    for (&id, &rec) in &records_by_id {
        let dependency_ids = deps_by_id.get(&id).cloned().unwrap_or_default();
        let dependent_ids = dependents_by_id.get(&id).cloned().unwrap_or_default();
        let is_root = dependency_ids.is_empty();
        let is_leaf = dependent_ids.is_empty();
        if is_root {
            roots.push(id);
        }
        if is_leaf {
            leaves.push(id);
        }

        let studio = classify_studio(rec);
        *studio_counts.entry(studio.clone()).or_insert(0) += 1;
        *kind_counts.entry(rec.kind.as_str().to_owned()).or_insert(0) += 1;

        for &to_id in &dependency_ids {
            let to_uri = records_by_id
                .get(&to_id)
                .map_or_else(|| format!("{to_id:?}"), |r| r.uri.clone());
            edges.push(LineageEdge {
                from_id: id,
                from_uri: rec.uri.clone(),
                to_id,
                to_uri,
            });
        }

        nodes.push(LineageNode {
            id,
            uri: rec.uri.clone(),
            kind: rec.kind,
            studio,
            version: rec.version,
            fnv64_hex: format!("{:016x}", rec.content_hash),
            sha256_hex: sha256_hex(&rec.payload),
            payload_len: rec.payload.len() as u64,
            metadata: rec.metadata.clone(),
            provenance: db.provenance(id).map(LineageProvenance::from_record),
            dependency_ids,
            dependent_ids,
            topo_depth: topo.depths.get(&id).copied(),
            is_root,
            is_leaf,
        });
    }

    edges.sort_by_key(|e| (e.from_id, e.to_id));
    let mut report = AssetLineageReport {
        schema: LINEAGE_REPORT_SCHEMA.to_owned(),
        asset_count: nodes.len(),
        edge_count: edges.len(),
        nodes,
        edges,
        topological_order: if has_cycle { Vec::new() } else { topo.order },
        roots,
        leaves,
        has_cycle,
        cycle_nodes: topo.cycle_nodes,
        studio_counts,
        kind_counts,
        store_audit,
        graph_sha256: String::new(),
    };

    let body = report.body_json_map()?;
    let canonical = to_json_canonical(&JsonValue::Object(body))
        .map_err(|e| AssetLineageError::InvalidInput(e.to_string()))?;
    report.graph_sha256 = sha256_hex(canonical.as_bytes());
    Ok(report)
}

/// Export a self-verifying portable bundle from `db` and `source_root` into `bundle_dir`.
///
/// Validates all referenced artifact paths against traversal and symlink escape before
/// writing anything, verifies in-memory payload hashes (when `spec.verify_source_hashes`
/// is `true`), copies payloads and artifacts with SHA-256 + FNV-1a verification, optionally
/// writes and audits an `asset-db` store snapshot, and emits a checksummed
/// `bundle_manifest.json`.
pub fn export_portable_bundle(
    db: &AssetDb,
    source_root: &Path,
    bundle_dir: &Path,
    spec: &BundleExportSpec,
) -> Result<PortableBundleManifest, AssetLineageError> {
    validate_bundle_id(&spec.bundle_id)?;
    if !spec.include_payloads {
        return Err(AssetLineageError::InvalidInput(
            "portable bundles require include_payloads=true".to_owned(),
        ));
    }
    if let Some(desc) = &spec.description {
        validate_no_nul(desc, "description")?;
    }
    for key in &spec.artifact_meta_keys {
        validate_non_empty_safe_text("artifact_meta_keys", key, MAX_LABEL_LEN)?;
    }

    validate_existing_real_dir(source_root, "source_root")?;
    validate_target_dir_not_symlink(bundle_dir, "bundle_dir")?;

    let packed = db.snapshot_packed_graph();
    let selected_ids = select_export_asset_ids(db, &packed, spec)?;
    if selected_ids.len() > MAX_BUNDLE_ASSETS {
        return Err(AssetLineageError::InvalidInput(format!(
            "selected asset count {} exceeds limit {MAX_BUNDLE_ASSETS}",
            selected_ids.len()
        )));
    }

    // Collect assets, verify payload hashes, and gather referenced relative artifact paths.
    let mut artifact_refs: BTreeMap<String, BTreeSet<AssetId>> = BTreeMap::new();
    let mut unique_payloads: BTreeMap<String, (u64, &[u8])> = BTreeMap::new();
    let mut assets = Vec::with_capacity(selected_ids.len());
    let mut seen_uris = BTreeSet::new();

    for &id in &selected_ids {
        let rec = db.get(id).ok_or(AssetLineageError::MissingAsset(id))?;
        if rec.id.0 == 0 {
            return Err(AssetLineageError::InvalidInput(
                "asset id 0 is not exportable".to_owned(),
            ));
        }
        validate_non_empty_safe_text("asset.uri", &rec.uri, MAX_URI_LEN)?;
        if !seen_uris.insert(rec.uri.clone()) {
            return Err(AssetLineageError::InvalidInput(format!(
                "duplicate asset uri '{}'",
                rec.uri
            )));
        }
        for (k, v) in &rec.metadata {
            validate_no_nul(k, "metadata key")?;
            validate_no_nul(v, "metadata value")?;
        }
        if (rec.payload.len() as u64) > MAX_SINGLE_FILE_BYTES {
            return Err(AssetLineageError::InvalidInput(format!(
                "asset '{}' payload exceeds {MAX_SINGLE_FILE_BYTES} bytes",
                rec.uri
            )));
        }
        let actual_fnv = fnv1a_64(&rec.payload);
        if spec.verify_source_hashes && actual_fnv != rec.content_hash {
            return Err(AssetLineageError::HashMismatch {
                subject: rec.uri.clone(),
                expected: format!("{:016x}", rec.content_hash),
                actual: format!("{actual_fnv:016x}"),
            });
        }
        let sha_hex = sha256_hex(&rec.payload);
        unique_payloads
            .entry(sha_hex.clone())
            .or_insert((actual_fnv, rec.payload.as_slice()));

        for key in &spec.artifact_meta_keys {
            if let Some(raw_rel) = rec.metadata.get(key) {
                let _ = validate_relative_path(raw_rel)?;
                artifact_refs
                    .entry(raw_rel.clone())
                    .or_default()
                    .insert(id);
            }
        }

        let provenance = if spec.include_provenance {
            match db.provenance(id) {
                Some(prov) => {
                    let lp = LineageProvenance::from_record(prov);
                    for parent in &lp.parent_hashes {
                        validate_sha256_hex(parent, "provenance.parent_hashes")?;
                    }
                    Some(lp)
                }
                None => None,
            }
        } else {
            None
        };

        assets.push(BundleAssetEntry {
            id,
            uri: rec.uri.clone(),
            kind: rec.kind,
            studio: classify_studio(rec),
            version: rec.version,
            fnv64_hex: format!("{actual_fnv:016x}"),
            sha256_hex: sha_hex.clone(),
            payload_len: rec.payload.len() as u64,
            payload_rel_path: format!("{BUNDLE_PAYLOADS_DIR}/{sha_hex}"),
            metadata: rec.metadata.clone(),
            provenance,
        });
    }

    for raw_rel in &spec.extra_artifacts {
        let _ = validate_relative_path(raw_rel)?;
        artifact_refs.entry(raw_rel.clone()).or_default();
    }

    if artifact_refs.len() > MAX_BUNDLE_ARTIFACTS {
        return Err(AssetLineageError::InvalidInput(format!(
            "artifact count {} exceeds limit {MAX_BUNDLE_ARTIFACTS}",
            artifact_refs.len()
        )));
    }

    // Collect dependency edges restricted to the exported asset subset.
    let mut dependencies = Vec::new();
    for &from_id in &selected_ids {
        let mut deps = packed.dependencies(from_id);
        deps.sort_unstable();
        for to_id in deps {
            if selected_ids.contains(&to_id) {
                dependencies.push(BundleDependencyEdge { from_id, to_id });
            }
        }
    }
    dependencies.sort_by_key(|e| (e.from_id, e.to_id));

    // Pre-verify all referenced artifacts under source_root before writing bundle_dir.
    let mut verified_artifacts: Vec<(String, PathBuf, FileDigest)> =
        Vec::with_capacity(artifact_refs.len());
    for raw_rel in artifact_refs.keys() {
        let rel_path = validate_relative_path(raw_rel)?;
        let src_path = ensure_no_symlink_under_root(source_root, &rel_path, true)?;
        let digest = hash_regular_file(&src_path, MAX_SINGLE_FILE_BYTES)?;
        verified_artifacts.push((raw_rel.clone(), rel_path, digest));
    }

    // Ensure bundle directories exist without following symlinks.
    ensure_real_dir(bundle_dir)?;
    let payloads_dir = bundle_dir.join(BUNDLE_PAYLOADS_DIR);
    ensure_real_dir(&payloads_dir)?;
    if !verified_artifacts.is_empty() {
        let artifacts_dir = bundle_dir.join(BUNDLE_ARTIFACTS_DIR);
        ensure_real_dir(&artifacts_dir)?;
    }

    // Write unique content-addressed payloads.
    for (sha_hex, (_fnv, bytes)) in &unique_payloads {
        let target = payloads_dir.join(sha_hex);
        ensure_file_target_not_symlink(&target)?;
        write_atomic_file(&target, bytes)?;
    }

    // Copy and verify every artifact into bundle_dir/artifacts/<relative_path>.
    let mut artifacts = Vec::with_capacity(verified_artifacts.len());
    for (raw_rel, rel_path, expected) in verified_artifacts {
        let src_path = ensure_no_symlink_under_root(source_root, &rel_path, true)?;
        let bundle_rel_path = format!("{BUNDLE_ARTIFACTS_DIR}/{raw_rel}");
        let bundle_rel_buf = validate_relative_path(&bundle_rel_path)?;
        let dst_path = ensure_parent_dirs_no_symlink(bundle_dir, &bundle_rel_buf)?;
        copy_file_verified_atomic(&src_path, &dst_path, &raw_rel, &expected)?;

        let asset_ids: Vec<AssetId> = artifact_refs
            .get(&raw_rel)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default();
        artifacts.push(BundleArtifactEntry {
            relative_path: raw_rel,
            bundle_rel_path,
            sha256_hex: expected.sha256_hex,
            fnv64_hex: format!("{:016x}", expected.fnv64),
            len: expected.len,
            asset_ids,
        });
    }

    // Optionally persist and audit an asset-db store snapshot of the exported subset.
    if spec.include_store_snapshot {
        let store_dir = bundle_dir.join(BUNDLE_STORE_DIR);
        validate_target_dir_not_symlink(&store_dir, "bundle store_dir")?;
        if store_dir.exists() {
            ensure_existing_dir_no_symlink_tree(&store_dir)?;
        }
        let snapshot_db = build_subset_db(db, &selected_ids, &dependencies, spec.include_provenance)?;
        snapshot_db.save_to_dir(&store_dir)?;
        let audit = verify_store_dir(&store_dir)?;
        if !audit.is_clean() {
            return Err(AssetLineageError::StoreAuditFailed(audit.issues.join("; ")));
        }
    }

    let mut manifest = PortableBundleManifest {
        schema: PORTABLE_BUNDLE_SCHEMA.to_owned(),
        bundle_id: spec.bundle_id.clone(),
        description: spec.description.clone(),
        has_store_snapshot: spec.include_store_snapshot,
        assets,
        dependencies,
        artifacts,
        manifest_sha256: String::new(),
    };
    let body = manifest.body_json_map()?;
    let body_canonical = to_json_canonical(&JsonValue::Object(body))
        .map_err(|e| AssetLineageError::InvalidInput(e.to_string()))?;
    manifest.manifest_sha256 = sha256_hex(body_canonical.as_bytes());

    let manifest_json = manifest.to_pretty_json()?;
    let manifest_path = bundle_dir.join(BUNDLE_MANIFEST_FILE);
    ensure_file_target_not_symlink(&manifest_path)?;
    write_atomic_file(&manifest_path, manifest_json.as_bytes())?;

    Ok(manifest)
}

/// Verify a portable bundle strictly and import its assets, dependency edges, provenance,
/// and referenced artifacts into `dest_root` and `db`.
///
/// Fail-closed contract: manifest checksum, schema, path safety, symlink checks, DAG
/// acyclicity, every payload hash, every artifact hash, optional store audit, and all
/// `AssetDb` mutations are verified on a staged clone *before* `db` is mutated.
pub fn verify_and_import_bundle(
    bundle_dir: &Path,
    dest_root: &Path,
    db: &mut AssetDb,
) -> Result<BundleImportReport, AssetLineageError> {
    validate_existing_real_dir(bundle_dir, "bundle_dir")?;
    validate_target_dir_not_symlink(dest_root, "dest_root")?;

    // 1. Read and strictly verify manifest checksum, schema, bounds, paths, and DAG.
    let manifest_rel = validate_relative_path(BUNDLE_MANIFEST_FILE)?;
    let manifest_path = ensure_no_symlink_under_root(bundle_dir, &manifest_rel, true)?;
    let manifest_bytes = read_regular_file_bounded(&manifest_path, MAX_MANIFEST_BYTES as u64)?;
    let manifest_text = String::from_utf8(manifest_bytes).map_err(|_| {
        AssetLineageError::ManifestCorrupt("bundle manifest is not valid UTF-8".to_owned())
    })?;
    let manifest = PortableBundleManifest::parse_and_verify(&manifest_text)?;

    // 2. Verify optional embedded asset-db store snapshot if present.
    let store_audit = if manifest.has_store_snapshot {
        let store_rel = validate_relative_path(BUNDLE_STORE_DIR)?;
        let store_dir = ensure_no_symlink_under_root(bundle_dir, &store_rel, false)?;
        let audit = verify_store_dir(&store_dir)?;
        if !audit.is_clean() {
            return Err(AssetLineageError::StoreAuditFailed(audit.issues.join("; ")));
        }
        Some(StoreAuditSummary::from_audit(audit))
    } else {
        None
    };

    // 3. Verify every payload file in bundle_dir and load verified bytes for staging.
    let mut verified_payloads: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for asset in &manifest.assets {
        if verified_payloads.contains_key(&asset.sha256_hex) {
            continue;
        }
        let payload_rel = validate_relative_path(&asset.payload_rel_path)?;
        let payload_path = match ensure_no_symlink_under_root(bundle_dir, &payload_rel, true) {
            Ok(p) => p,
            Err(AssetLineageError::MissingArtifact { .. }) => {
                return Err(AssetLineageError::MissingPayload {
                    sha256: asset.sha256_hex.clone(),
                });
            }
            Err(e) => return Err(e),
        };
        let bytes = read_regular_file_bounded(&payload_path, MAX_SINGLE_FILE_BYTES)?;
        verify_bytes_against_expected(
            &asset.payload_rel_path,
            &bytes,
            asset.payload_len,
            &asset.sha256_hex,
            &asset.fnv64_hex,
        )?;
        verified_payloads.insert(asset.sha256_hex.clone(), bytes);
    }

    // 4. Verify every artifact file in bundle_dir and check destination path safety.
    let mut verified_art_plans: Vec<(&BundleArtifactEntry, PathBuf, FileDigest)> =
        Vec::with_capacity(manifest.artifacts.len());
    for art in &manifest.artifacts {
        let bundle_rel = validate_relative_path(&art.bundle_rel_path)?;
        let src_path = ensure_no_symlink_under_root(bundle_dir, &bundle_rel, true)?;
        let expected_fnv = parse_fnv64_hex(&art.fnv64_hex, &art.relative_path)?;
        let expected = FileDigest {
            len: art.len,
            fnv64: expected_fnv,
            sha256_hex: art.sha256_hex.clone(),
        };
        let actual = hash_regular_file(&src_path, MAX_SINGLE_FILE_BYTES)?;
        verify_digest_equal(&art.bundle_rel_path, &expected, &actual)?;

        // Check destination does not already traverse or land on a symlink.
        let dest_rel = validate_relative_path(&art.relative_path)?;
        if dest_root.exists() {
            check_existing_prefix_no_symlink(dest_root, &dest_rel)?;
        }
        verified_art_plans.push((art, dest_rel, expected));
    }

    // 5. Stage all AssetDb mutations on a clone so any error leaves caller's `db` untouched.
    let mut staged_db = db.clone();
    let asset_by_id: BTreeMap<AssetId, &BundleAssetEntry> =
        manifest.assets.iter().map(|a| (a.id, a)).collect();
    let all_ids: BTreeSet<AssetId> = asset_by_id.keys().copied().collect();
    let mut adj: BTreeMap<AssetId, Vec<AssetId>> =
        all_ids.iter().map(|&id| (id, Vec::new())).collect();
    for edge in &manifest.dependencies {
        adj.entry(edge.from_id).or_default().push(edge.to_id);
    }
    let topo = compute_kahn_topo(&all_ids, &adj);
    if !topo.cycle_nodes.is_empty() {
        return Err(AssetLineageError::CycleDetected {
            nodes: topo.cycle_nodes,
        });
    }

    let mut id_map = BTreeMap::new();
    for bundle_id in topo.order {
        let entry = asset_by_id
            .get(&bundle_id)
            .ok_or(AssetLineageError::MissingAsset(bundle_id))?;
        let payload = verified_payloads
            .get(&entry.sha256_hex)
            .cloned()
            .ok_or_else(|| AssetLineageError::MissingPayload {
                sha256: entry.sha256_hex.clone(),
            })?;
        // Double-check payload length & hashes match this asset entry (guards against
        // two assets claiming the same sha256 with conflicting len/fnv64).
        verify_bytes_against_expected(
            &entry.uri,
            &payload,
            entry.payload_len,
            &entry.sha256_hex,
            &entry.fnv64_hex,
        )?;
        let dst_id = staged_db.upsert(
            entry.uri.clone(),
            entry.kind,
            payload,
            entry.metadata.clone(),
        );
        if let Some(prov) = &entry.provenance {
            staged_db.set_provenance(dst_id, prov.to_record())?;
        }
        id_map.insert(bundle_id, dst_id);
    }

    for edge in &manifest.dependencies {
        let from_dst = *id_map
            .get(&edge.from_id)
            .ok_or(AssetLineageError::MissingAsset(edge.from_id))?;
        let to_dst = *id_map
            .get(&edge.to_id)
            .ok_or(AssetLineageError::MissingAsset(edge.to_id))?;
        staged_db.add_dependency(from_dst, to_dst)?;
    }

    // 6. Copy verified artifacts into dest_root atomically with inline re-verification.
    let mut bytes_copied = 0u64;
    let mut imported_artifacts = Vec::with_capacity(verified_art_plans.len());
    if !verified_art_plans.is_empty() {
        ensure_real_dir(dest_root)?;
    }
    for (art, dest_rel, expected) in verified_art_plans {
        let bundle_rel = validate_relative_path(&art.bundle_rel_path)?;
        let src_path = ensure_no_symlink_under_root(bundle_dir, &bundle_rel, true)?;
        let dst_path = ensure_parent_dirs_no_symlink(dest_root, &dest_rel)?;
        copy_file_verified_atomic(&src_path, &dst_path, &art.relative_path, &expected)?;
        bytes_copied = bytes_copied.saturating_add(expected.len);
        imported_artifacts.push(art.relative_path.clone());
    }

    // 7. Commit staged AssetDb only after every verification and copy succeeded.
    *db = staged_db;

    Ok(BundleImportReport {
        bundle_id: manifest.bundle_id,
        schema: manifest.schema,
        manifest_sha256: manifest.manifest_sha256,
        imported_asset_count: manifest.assets.len(),
        imported_edge_count: manifest.dependencies.len(),
        imported_artifact_count: imported_artifacts.len(),
        bytes_copied,
        id_map,
        imported_artifacts,
        store_audit,
    })
}

// ---------------------------------------------------------------------------
// Internal graph & selection helpers
// ---------------------------------------------------------------------------

struct TopoResult {
    order: Vec<AssetId>,
    depths: BTreeMap<AssetId, usize>,
    cycle_nodes: Vec<AssetId>,
}

/// Deterministic Kahn topological sort where upstream dependencies precede dependents.
fn compute_kahn_topo(
    nodes: &BTreeSet<AssetId>,
    deps_by_id: &BTreeMap<AssetId, Vec<AssetId>>,
) -> TopoResult {
    let mut remaining_deps: BTreeMap<AssetId, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<AssetId, Vec<AssetId>> = BTreeMap::new();

    for &id in nodes {
        let deps = deps_by_id.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        let mut unique_deps = BTreeSet::new();
        for &d in deps {
            if nodes.contains(&d) && unique_deps.insert(d) {
                dependents.entry(d).or_default().push(id);
            }
        }
        remaining_deps.insert(id, unique_deps.len());
    }

    let mut ready: BTreeSet<AssetId> = remaining_deps
        .iter()
        .filter_map(|(&id, &deg)| (deg == 0).then_some(id))
        .collect();
    let mut order = Vec::with_capacity(nodes.len());
    let mut depths: BTreeMap<AssetId, usize> = BTreeMap::new();

    while let Some(id) = ready.pop_first() {
        let depth = deps_by_id
            .get(&id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
            .iter()
            .filter_map(|d| depths.get(d).copied())
            .max()
            .map_or(0, |m| m.saturating_add(1));
        depths.insert(id, depth);
        order.push(id);

        if let Some(children) = dependents.get(&id) {
            for &child in children {
                if let Some(deg) = remaining_deps.get_mut(&child)
                    && *deg > 0
                {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(child);
                    }
                }
            }
        }
    }

    let cycle_nodes: Vec<AssetId> = remaining_deps
        .into_iter()
        .filter_map(|(id, deg)| (deg > 0).then_some(id))
        .collect();

    TopoResult {
        order,
        depths,
        cycle_nodes,
    }
}

fn select_export_asset_ids(
    db: &AssetDb,
    packed: &PackedCsrGraph,
    spec: &BundleExportSpec,
) -> Result<BTreeSet<AssetId>, AssetLineageError> {
    let Some(roots) = &spec.root_asset_ids else {
        let mut all = BTreeSet::new();
        for rec in db.records() {
            all.insert(rec.id);
        }
        return Ok(all);
    };

    let mut selected = BTreeSet::new();
    let mut stack = Vec::new();
    for &id in roots {
        if db.get(id).is_none() {
            return Err(AssetLineageError::MissingAsset(id));
        }
        if selected.insert(id) && spec.include_transitive_dependencies {
            stack.push(id);
        }
    }

    while let Some(cur) = stack.pop() {
        for dep in packed.dependencies(cur) {
            if selected.insert(dep) {
                stack.push(dep);
            }
        }
    }
    Ok(selected)
}

fn build_subset_db(
    source: &AssetDb,
    selected_ids: &BTreeSet<AssetId>,
    dependencies: &[BundleDependencyEdge],
    include_provenance: bool,
) -> Result<AssetDb, AssetLineageError> {
    let mut out = AssetDb::new();
    let mut id_map = BTreeMap::new();
    for &id in selected_ids {
        let rec = source.get(id).ok_or(AssetLineageError::MissingAsset(id))?;
        let new_id = out.upsert(
            rec.uri.clone(),
            rec.kind,
            rec.payload.as_ref().clone(),
            rec.metadata.clone(),
        );
        if include_provenance && let Some(prov) = source.provenance(id) {
            out.set_provenance(new_id, prov.clone())?;
        }
        id_map.insert(id, new_id);
    }
    for edge in dependencies {
        let from_new = *id_map
            .get(&edge.from_id)
            .ok_or(AssetLineageError::MissingAsset(edge.from_id))?;
        let to_new = *id_map
            .get(&edge.to_id)
            .ok_or(AssetLineageError::MissingAsset(edge.to_id))?;
        out.add_dependency(from_new, to_new)?;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Filesystem safety, symlink rejection & atomic SHA-256 verification helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileDigest {
    len: u64,
    fnv64: u64,
    sha256_hex: String,
}

fn io_err(path: &Path, err: std::io::Error) -> AssetLineageError {
    AssetLineageError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

fn validate_dir_arg(dir: &Path, label: &str) -> Result<(), AssetLineageError> {
    let raw = dir.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return Err(AssetLineageError::InvalidPath {
            path: raw.into_owned(),
            reason: format!("{label} must be non-empty and free of NUL bytes"),
        });
    }
    Ok(())
}

fn validate_existing_real_dir(dir: &Path, label: &str) -> Result<(), AssetLineageError> {
    validate_dir_arg(dir, label)?;
    let meta = fs::symlink_metadata(dir).map_err(|e| io_err(dir, e))?;
    if meta.file_type().is_symlink() {
        return Err(AssetLineageError::SymlinkRejected {
            path: dir.to_path_buf(),
            reason: format!("{label} must not be a symlink"),
        });
    }
    if !meta.is_dir() {
        return Err(AssetLineageError::InvalidPath {
            path: dir.display().to_string(),
            reason: format!("{label} is not a directory"),
        });
    }
    Ok(())
}

fn validate_target_dir_not_symlink(dir: &Path, label: &str) -> Result<(), AssetLineageError> {
    validate_dir_arg(dir, label)?;
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => Err(AssetLineageError::SymlinkRejected {
            path: dir.to_path_buf(),
            reason: format!("{label} must not be a symlink"),
        }),
        Ok(meta) if !meta.is_dir() => Err(AssetLineageError::InvalidPath {
            path: dir.display().to_string(),
            reason: format!("{label} exists and is not a directory"),
        }),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(dir, e)),
    }
}

fn ensure_real_dir(dir: &Path) -> Result<(), AssetLineageError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => Err(AssetLineageError::SymlinkRejected {
            path: dir.to_path_buf(),
            reason: "directory must not be a symlink".to_owned(),
        }),
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(AssetLineageError::InvalidPath {
            path: dir.display().to_string(),
            reason: "path exists and is not a directory".to_owned(),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir).map_err(|err| io_err(dir, err))
        }
        Err(e) => Err(io_err(dir, e)),
    }
}

fn ensure_existing_dir_no_symlink_tree(dir: &Path) -> Result<(), AssetLineageError> {
    let meta = fs::symlink_metadata(dir).map_err(|e| io_err(dir, e))?;
    if meta.file_type().is_symlink() {
        return Err(AssetLineageError::SymlinkRejected {
            path: dir.to_path_buf(),
            reason: "directory must not be a symlink".to_owned(),
        });
    }
    if !meta.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(|e| io_err(dir, e))? {
        let entry = entry.map_err(|e| io_err(dir, e))?;
        let path = entry.path();
        let entry_meta = fs::symlink_metadata(&path).map_err(|e| io_err(&path, e))?;
        if entry_meta.file_type().is_symlink() {
            return Err(AssetLineageError::SymlinkRejected {
                path,
                reason: "symlink inside store directory is forbidden".to_owned(),
            });
        }
        if entry_meta.is_dir() {
            ensure_existing_dir_no_symlink_tree(&path)?;
        }
    }
    Ok(())
}

fn ensure_file_target_not_symlink(path: &Path) -> Result<(), AssetLineageError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(AssetLineageError::SymlinkRejected {
            path: path.to_path_buf(),
            reason: "target file must not be a symlink".to_owned(),
        }),
        Ok(meta) if !meta.file_type().is_file() => Err(AssetLineageError::InvalidPath {
            path: path.display().to_string(),
            reason: "target path exists and is not a regular file".to_owned(),
        }),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(path, e)),
    }
}

/// Resolve `rel` strictly inside `root`, rejecting any symlink component or escape.
fn ensure_no_symlink_under_root(
    root: &Path,
    rel: &Path,
    must_be_file: bool,
) -> Result<PathBuf, AssetLineageError> {
    let root_meta = fs::symlink_metadata(root).map_err(|e| io_err(root, e))?;
    if root_meta.file_type().is_symlink() {
        return Err(AssetLineageError::SymlinkRejected {
            path: root.to_path_buf(),
            reason: "root directory must not be a symlink".to_owned(),
        });
    }
    let canon_root = fs::canonicalize(root).map_err(|e| io_err(root, e))?;
    let mut cur = canon_root.clone();

    for comp in rel.components() {
        let Component::Normal(seg) = comp else {
            return Err(AssetLineageError::InvalidPath {
                path: rel.display().to_string(),
                reason: "non-normal path component".to_owned(),
            });
        };
        cur.push(seg);
        let meta = match fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(AssetLineageError::MissingArtifact { path: cur });
            }
            Err(e) => return Err(io_err(&cur, e)),
        };
        if meta.file_type().is_symlink() {
            return Err(AssetLineageError::SymlinkRejected {
                path: cur,
                reason: "symlink component under root is forbidden".to_owned(),
            });
        }
    }

    let canon_target = fs::canonicalize(&cur).map_err(|e| io_err(&cur, e))?;
    if !canon_target.starts_with(&canon_root) {
        return Err(AssetLineageError::SymlinkRejected {
            path: cur,
            reason: "resolved path escapes root directory".to_owned(),
        });
    }
    let final_meta = fs::symlink_metadata(&canon_target).map_err(|e| io_err(&canon_target, e))?;
    if must_be_file && !final_meta.file_type().is_file() {
        return Err(AssetLineageError::InvalidPath {
            path: cur.display().to_string(),
            reason: "expected a regular file".to_owned(),
        });
    }
    if !must_be_file && !final_meta.is_dir() {
        return Err(AssetLineageError::InvalidPath {
            path: cur.display().to_string(),
            reason: "expected a directory".to_owned(),
        });
    }
    Ok(canon_target)
}

fn check_existing_prefix_no_symlink(root: &Path, rel: &Path) -> Result<(), AssetLineageError> {
    let mut cur = root.to_path_buf();
    let components: Vec<Component<'_>> = rel.components().collect();
    for (idx, comp) in components.iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Err(AssetLineageError::InvalidPath {
                path: rel.display().to_string(),
                reason: "non-normal path component".to_owned(),
            });
        };
        cur.push(seg);
        let is_last = idx + 1 == components.len();
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(AssetLineageError::SymlinkRejected {
                    path: cur,
                    reason: "destination path contains a symlink".to_owned(),
                });
            }
            Ok(meta) if !is_last && !meta.is_dir() => {
                return Err(AssetLineageError::InvalidPath {
                    path: cur.display().to_string(),
                    reason: "destination parent exists and is not a directory".to_owned(),
                });
            }
            Ok(meta) if is_last && !meta.file_type().is_file() => {
                return Err(AssetLineageError::InvalidPath {
                    path: cur.display().to_string(),
                    reason: "destination path exists and is not a regular file".to_owned(),
                });
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(io_err(&cur, e)),
        }
    }
    Ok(())
}

fn ensure_parent_dirs_no_symlink(root: &Path, rel: &Path) -> Result<PathBuf, AssetLineageError> {
    ensure_real_dir(root)?;
    let canon_root = fs::canonicalize(root).map_err(|e| io_err(root, e))?;
    let mut cur = canon_root.clone();
    let components: Vec<Component<'_>> = rel.components().collect();
    if components.is_empty() {
        return Err(AssetLineageError::InvalidPath {
            path: rel.display().to_string(),
            reason: "empty relative path".to_owned(),
        });
    }
    for (idx, comp) in components.iter().enumerate() {
        let Component::Normal(seg) = comp else {
            return Err(AssetLineageError::InvalidPath {
                path: rel.display().to_string(),
                reason: "non-normal path component".to_owned(),
            });
        };
        cur.push(seg);
        let is_last = idx + 1 == components.len();
        if !is_last {
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(AssetLineageError::SymlinkRejected {
                        path: cur,
                        reason: "destination parent must not be a symlink".to_owned(),
                    });
                }
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return Err(AssetLineageError::InvalidPath {
                        path: cur.display().to_string(),
                        reason: "destination parent exists and is not a directory".to_owned(),
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&cur).map_err(|err| io_err(&cur, err))?;
                }
                Err(e) => return Err(io_err(&cur, e)),
            }
        } else {
            ensure_file_target_not_symlink(&cur)?;
        }
    }
    if !cur.starts_with(&canon_root) {
        return Err(AssetLineageError::SymlinkRejected {
            path: cur,
            reason: "destination path escapes root".to_owned(),
        });
    }
    Ok(cur)
}

fn hash_regular_file(path: &Path, max_bytes: u64) -> Result<FileDigest, AssetLineageError> {
    let meta = fs::symlink_metadata(path).map_err(|e| io_err(path, e))?;
    if meta.file_type().is_symlink() {
        return Err(AssetLineageError::SymlinkRejected {
            path: path.to_path_buf(),
            reason: "file must not be a symlink".to_owned(),
        });
    }
    if !meta.file_type().is_file() {
        return Err(AssetLineageError::InvalidPath {
            path: path.display().to_string(),
            reason: "not a regular file".to_owned(),
        });
    }
    if meta.len() > max_bytes {
        return Err(AssetLineageError::LengthMismatch {
            subject: path.display().to_string(),
            expected: max_bytes,
            actual: meta.len(),
        });
    }

    let mut file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut hasher = Sha256Hasher::new();
    let mut fnv = FNV1A64_OFFSET;
    let mut total = 0u64;
    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf).map_err(|e| io_err(path, e))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(AssetLineageError::LengthMismatch {
                subject: path.display().to_string(),
                expected: max_bytes,
                actual: total,
            });
        }
        hasher.update(&buf[..n]);
        fnv = fnv1a64_update(fnv, &buf[..n]);
    }
    Ok(FileDigest {
        len: total,
        fnv64: fnv,
        sha256_hex: hasher.finalize_hex(),
    })
}

fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>, AssetLineageError> {
    let meta = fs::symlink_metadata(path).map_err(|e| io_err(path, e))?;
    if meta.file_type().is_symlink() {
        return Err(AssetLineageError::SymlinkRejected {
            path: path.to_path_buf(),
            reason: "file must not be a symlink".to_owned(),
        });
    }
    if !meta.file_type().is_file() {
        return Err(AssetLineageError::InvalidPath {
            path: path.display().to_string(),
            reason: "not a regular file".to_owned(),
        });
    }
    if meta.len() > max_bytes {
        return Err(AssetLineageError::LengthMismatch {
            subject: path.display().to_string(),
            expected: max_bytes,
            actual: meta.len(),
        });
    }
    let mut file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut out = Vec::with_capacity(meta.len().min(IO_CHUNK_BYTES as u64) as usize);
    let mut buf = vec![0u8; IO_CHUNK_BYTES];
    loop {
        let n = file.read(&mut buf).map_err(|e| io_err(path, e))?;
        if n == 0 {
            break;
        }
        if (out.len() as u64).saturating_add(n as u64) > max_bytes {
            return Err(AssetLineageError::LengthMismatch {
                subject: path.display().to_string(),
                expected: max_bytes,
                actual: (out.len() as u64).saturating_add(n as u64),
            });
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

fn write_atomic_file(target: &Path, bytes: &[u8]) -> Result<(), AssetLineageError> {
    let parent = target.parent().ok_or_else(|| AssetLineageError::InvalidPath {
        path: target.display().to_string(),
        reason: "target has no parent directory".to_owned(),
    })?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| AssetLineageError::InvalidPath {
            path: target.display().to_string(),
            reason: "target has invalid UTF-8 filename".to_owned(),
        })?;
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".tmp.{file_name}.{}.{seq}", std::process::id()));

    let res = (|| -> Result<(), AssetLineageError> {
        let mut tmp = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| io_err(&tmp_path, e))?;
        tmp.write_all(bytes).map_err(|e| io_err(&tmp_path, e))?;
        tmp.sync_all().map_err(|e| io_err(&tmp_path, e))?;
        drop(tmp);
        fs::rename(&tmp_path, target).map_err(|e| io_err(target, e))?;
        Ok(())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn copy_file_verified_atomic(
    src: &Path,
    dst: &Path,
    subject: &str,
    expected: &FileDigest,
) -> Result<(), AssetLineageError> {
    let parent = dst.parent().ok_or_else(|| AssetLineageError::InvalidPath {
        path: dst.display().to_string(),
        reason: "destination has no parent directory".to_owned(),
    })?;
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| AssetLineageError::InvalidPath {
            path: dst.display().to_string(),
            reason: "destination has invalid UTF-8 filename".to_owned(),
        })?;
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".tmp.{file_name}.{}.{seq}", std::process::id()));

    let res = (|| -> Result<(), AssetLineageError> {
        let mut reader = File::open(src).map_err(|e| io_err(src, e))?;
        let mut tmp = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .map_err(|e| io_err(&tmp_path, e))?;
        let mut hasher = Sha256Hasher::new();
        let mut fnv = FNV1A64_OFFSET;
        let mut total = 0u64;
        let mut buf = vec![0u8; IO_CHUNK_BYTES];
        loop {
            let n = reader.read(&mut buf).map_err(|e| io_err(src, e))?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > expected.len {
                return Err(AssetLineageError::LengthMismatch {
                    subject: subject.to_owned(),
                    expected: expected.len,
                    actual: total,
                });
            }
            hasher.update(&buf[..n]);
            fnv = fnv1a64_update(fnv, &buf[..n]);
            tmp.write_all(&buf[..n]).map_err(|e| io_err(&tmp_path, e))?;
        }
        let actual = FileDigest {
            len: total,
            fnv64: fnv,
            sha256_hex: hasher.finalize_hex(),
        };
        verify_digest_equal(subject, expected, &actual)?;
        tmp.sync_all().map_err(|e| io_err(&tmp_path, e))?;
        drop(tmp);
        fs::rename(&tmp_path, dst).map_err(|e| io_err(dst, e))?;
        Ok(())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

fn verify_digest_equal(
    subject: &str,
    expected: &FileDigest,
    actual: &FileDigest,
) -> Result<(), AssetLineageError> {
    if actual.len != expected.len {
        return Err(AssetLineageError::LengthMismatch {
            subject: subject.to_owned(),
            expected: expected.len,
            actual: actual.len,
        });
    }
    if actual.sha256_hex != expected.sha256_hex {
        return Err(AssetLineageError::HashMismatch {
            subject: subject.to_owned(),
            expected: expected.sha256_hex.clone(),
            actual: actual.sha256_hex.clone(),
        });
    }
    if actual.fnv64 != expected.fnv64 {
        return Err(AssetLineageError::HashMismatch {
            subject: subject.to_owned(),
            expected: format!("{:016x}", expected.fnv64),
            actual: format!("{:016x}", actual.fnv64),
        });
    }
    Ok(())
}

fn verify_bytes_against_expected(
    subject: &str,
    bytes: &[u8],
    expected_len: u64,
    expected_sha256: &str,
    expected_fnv64_hex: &str,
) -> Result<(), AssetLineageError> {
    let expected_fnv = parse_fnv64_hex(expected_fnv64_hex, subject)?;
    let actual = FileDigest {
        len: bytes.len() as u64,
        fnv64: fnv1a_64(bytes),
        sha256_hex: sha256_hex(bytes),
    };
    let expected = FileDigest {
        len: expected_len,
        fnv64: expected_fnv,
        sha256_hex: expected_sha256.to_owned(),
    };
    verify_digest_equal(subject, &expected, &actual)
}

// ---------------------------------------------------------------------------
// Validation & JSON codec helpers
// ---------------------------------------------------------------------------

#[inline]
fn is_control_byte(b: u8) -> bool {
    b < 0x20 || b == 0x7f
}

fn validate_bundle_id(id: &str) -> Result<(), AssetLineageError> {
    if id.is_empty() || id.len() > MAX_BUNDLE_ID_LEN {
        return Err(AssetLineageError::InvalidInput(format!(
            "bundle_id length must be in 1..={MAX_BUNDLE_ID_LEN}"
        )));
    }
    if id == "." || id == ".." {
        return Err(AssetLineageError::InvalidInput(
            "bundle_id must not be '.' or '..'".to_owned(),
        ));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(AssetLineageError::InvalidInput(format!(
            "bundle_id '{id}' contains disallowed characters"
        )));
    }
    Ok(())
}

fn validate_no_nul(s: &str, field: &str) -> Result<(), AssetLineageError> {
    if s.contains('\0') {
        return Err(AssetLineageError::InvalidInput(format!(
            "{field} must not contain NUL bytes"
        )));
    }
    Ok(())
}

fn validate_non_empty_safe_text(
    field: &str,
    s: &str,
    max_len: usize,
) -> Result<(), AssetLineageError> {
    if s.is_empty() || s.len() > max_len {
        return Err(AssetLineageError::InvalidInput(format!(
            "{field} length must be in 1..={max_len}"
        )));
    }
    if s.bytes().any(is_control_byte) {
        return Err(AssetLineageError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(())
}

fn validate_sha256_hex(hex: &str, context: &str) -> Result<(), AssetLineageError> {
    if hex.len() != 64 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "invalid sha256 hex '{hex}' for {context}"
        )));
    }
    Ok(())
}

fn parse_fnv64_hex(hex: &str, context: &str) -> Result<u64, AssetLineageError> {
    if hex.len() != 16 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "invalid fnv64 hex '{hex}' for {context}"
        )));
    }
    u64::from_str_radix(hex, 16).map_err(|_| {
        AssetLineageError::ManifestCorrupt(format!("invalid fnv64 hex '{hex}' for {context}"))
    })
}

fn parse_asset_entry(val: &JsonValue, idx: usize) -> Result<BundleAssetEntry, AssetLineageError> {
    let label = format!("assets[{idx}]");
    let obj = expect_object(val, &label)?;
    let id = AssetId(get_positive_u64(obj, "id")?);
    let uri = get_non_empty_safe_string(obj, "uri", MAX_URI_LEN)?;
    let kind_raw = get_non_empty_safe_string(obj, "kind", 64)?;
    let kind = AssetKind::from_str(&kind_raw).map_err(|e| {
        AssetLineageError::ManifestCorrupt(format!("{label}.kind invalid: {e}"))
    })?;
    let studio = get_non_empty_safe_string(obj, "studio", 64)?;
    let version = get_positive_u64(obj, "version")?;
    let fnv64_hex = get_non_empty_safe_string(obj, "fnv64_hex", 16)?;
    let _ = parse_fnv64_hex(&fnv64_hex, &format!("{label}.fnv64_hex"))?;
    let sha256_hex = get_non_empty_safe_string(obj, "sha256_hex", 64)?;
    validate_sha256_hex(&sha256_hex, &format!("{label}.sha256_hex"))?;
    let payload_len = get_u64(obj, "payload_len")?;
    if payload_len > MAX_SINGLE_FILE_BYTES {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "{label}.payload_len exceeds limit {MAX_SINGLE_FILE_BYTES}"
        )));
    }
    let payload_rel_path = get_non_empty_safe_string(obj, "payload_rel_path", MAX_RELATIVE_PATH_LEN)?;
    let _ = validate_relative_path(&payload_rel_path)?;
    let expected_payload_rel = format!("{BUNDLE_PAYLOADS_DIR}/{sha256_hex}");
    if payload_rel_path != expected_payload_rel {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "{label}.payload_rel_path '{payload_rel_path}' must equal '{expected_payload_rel}'"
        )));
    }
    let metadata = get_string_map(obj, "metadata")?;
    let provenance = match obj.get("provenance") {
        None | Some(JsonValue::Null) => None,
        Some(pv) => Some(LineageProvenance::from_json_value(pv)?),
    };

    Ok(BundleAssetEntry {
        id,
        uri,
        kind,
        studio,
        version,
        fnv64_hex,
        sha256_hex,
        payload_len,
        payload_rel_path,
        metadata,
        provenance,
    })
}

fn parse_artifact_entry(
    val: &JsonValue,
    idx: usize,
    known_ids: &BTreeSet<AssetId>,
) -> Result<BundleArtifactEntry, AssetLineageError> {
    let label = format!("artifacts[{idx}]");
    let obj = expect_object(val, &label)?;
    let relative_path = get_non_empty_safe_string(obj, "relative_path", MAX_RELATIVE_PATH_LEN)?;
    let _ = validate_relative_path(&relative_path)?;
    let bundle_rel_path = get_non_empty_safe_string(obj, "bundle_rel_path", MAX_RELATIVE_PATH_LEN)?;
    let _ = validate_relative_path(&bundle_rel_path)?;
    let expected_bundle_rel = format!("{BUNDLE_ARTIFACTS_DIR}/{relative_path}");
    if bundle_rel_path != expected_bundle_rel {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "{label}.bundle_rel_path '{bundle_rel_path}' must equal '{expected_bundle_rel}'"
        )));
    }
    let sha256_hex = get_non_empty_safe_string(obj, "sha256_hex", 64)?;
    validate_sha256_hex(&sha256_hex, &format!("{label}.sha256_hex"))?;
    let fnv64_hex = get_non_empty_safe_string(obj, "fnv64_hex", 16)?;
    let _ = parse_fnv64_hex(&fnv64_hex, &format!("{label}.fnv64_hex"))?;
    let len = get_u64(obj, "len")?;
    if len > MAX_SINGLE_FILE_BYTES {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "{label}.len exceeds limit {MAX_SINGLE_FILE_BYTES}"
        )));
    }

    let asset_ids_arr = expect_array(
        obj.get("asset_ids").ok_or_else(|| {
            AssetLineageError::ManifestCorrupt(format!("{label} missing 'asset_ids'"))
        })?,
        &format!("{label}.asset_ids"),
    )?;
    let mut asset_ids = Vec::with_capacity(asset_ids_arr.len());
    for entry in asset_ids_arr {
        let raw_id = entry.as_u64().ok_or_else(|| {
            AssetLineageError::ManifestCorrupt(format!("{label}.asset_ids must be unsigned ints"))
        })?;
        let aid = AssetId(raw_id);
        if !known_ids.contains(&aid) {
            return Err(AssetLineageError::ManifestCorrupt(format!(
                "{label}.asset_ids references unknown asset {raw_id}"
            )));
        }
        asset_ids.push(aid);
    }

    Ok(BundleArtifactEntry {
        relative_path,
        bundle_rel_path,
        sha256_hex,
        fnv64_hex,
        len,
        asset_ids,
    })
}

fn expect_object<'a>(
    val: &'a JsonValue,
    context: &str,
) -> Result<&'a BTreeMap<String, JsonValue>, AssetLineageError> {
    val.as_object()
        .ok_or_else(|| AssetLineageError::ManifestCorrupt(format!("{context} must be an object")))
}

fn expect_array<'a>(
    val: &'a JsonValue,
    context: &str,
) -> Result<&'a [JsonValue], AssetLineageError> {
    val.as_array()
        .ok_or_else(|| AssetLineageError::ManifestCorrupt(format!("{context} must be an array")))
}

fn get_safe_string(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    max_len: usize,
    reject_empty: bool,
) -> Result<String, AssetLineageError> {
    let val = obj
        .get(key)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| AssetLineageError::ManifestCorrupt(format!("missing string '{key}'")))?;
    if reject_empty && val.is_empty() {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "field '{key}' must not be empty"
        )));
    }
    if val.len() > max_len {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "field '{key}' exceeds {max_len} bytes"
        )));
    }
    if val.bytes().any(is_control_byte) {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "field '{key}' contains control characters"
        )));
    }
    Ok(val.to_owned())
}

fn get_non_empty_safe_string(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
    max_len: usize,
) -> Result<String, AssetLineageError> {
    get_safe_string(obj, key, max_len, true)
}

fn get_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, AssetLineageError> {
    obj.get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| AssetLineageError::ManifestCorrupt(format!("invalid u64 field '{key}'")))
}

fn get_positive_u64(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<u64, AssetLineageError> {
    let v = get_u64(obj, key)?;
    if v == 0 {
        return Err(AssetLineageError::ManifestCorrupt(format!(
            "field '{key}' must be >= 1"
        )));
    }
    Ok(v)
}

fn get_string_map(
    obj: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<BTreeMap<String, String>, AssetLineageError> {
    let map_val = obj
        .get(key)
        .ok_or_else(|| AssetLineageError::ManifestCorrupt(format!("missing object '{key}'")))?;
    let map = expect_object(map_val, key)?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        validate_no_nul(k, key)?;
        let s = v.as_str().ok_or_else(|| {
            AssetLineageError::ManifestCorrupt(format!("{key}.{k} must be a string"))
        })?;
        validate_no_nul(s, &format!("{key}.{k}"))?;
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}

fn u64_to_json(v: u64, field: &str) -> Result<JsonValue, AssetLineageError> {
    i64::try_from(v)
        .map(JsonValue::Int)
        .map_err(|_| AssetLineageError::InvalidInput(format!("{field} value {v} exceeds i64::MAX")))
}

fn usize_to_json(v: usize, field: &str) -> Result<JsonValue, AssetLineageError> {
    i64::try_from(v)
        .map(JsonValue::Int)
        .map_err(|_| AssetLineageError::InvalidInput(format!("{field} value {v} exceeds i64::MAX")))
}

fn ids_to_json(ids: &[AssetId]) -> Result<JsonValue, AssetLineageError> {
    let mut arr = Vec::with_capacity(ids.len());
    for &id in ids {
        arr.push(u64_to_json(id.0, "asset_id")?);
    }
    Ok(JsonValue::Array(arr))
}

fn string_vec_to_json(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

fn string_map_to_json(map: &BTreeMap<String, String>) -> JsonValue {
    JsonValue::Object(
        map.iter()
            .map(|(k, v)| (k.clone(), JsonValue::String(v.clone())))
            .collect(),
    )
}

fn count_map_to_json(map: &BTreeMap<String, usize>) -> Result<JsonValue, AssetLineageError> {
    let mut out = BTreeMap::new();
    for (k, &v) in map {
        out.insert(k.clone(), usize_to_json(v, k)?);
    }
    Ok(JsonValue::Object(out))
}

fn sanitize_dot_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' {
            out.push(b as char);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "studio".to_owned()
    } else {
        out
    }
}

fn escape_dot_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out
}
