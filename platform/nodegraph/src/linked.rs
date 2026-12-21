//! Linked subgraph asset versioning, transitive staleness detection, and
//! atomic bottom-up recursive reload.
//!
//! `subgraph::reload_asset` reloads a single direct handle without tracking
//! content versions or nested dependency graphs. This module layers on top of
//! [`crate::subgraph`] without modifying it:
//! - [`asset_version`] computes a deterministic FIPS 180-4 SHA-256 hex digest
//!   via `foundation::sha256`.
//! - [`LinkedInstanceIndex`] scans a [`Graph`] and [`AssetSource`] to map
//!   direct outer instance nodes and their transitive nested subgraph assets
//!   to relative paths and recorded content versions.
//! - [`LinkedInstanceIndex::detect_staleness`] detects both directly stale and
//!   transitively stale instances (where a nested child asset changed).
//! - [`reload_linked_recursive`] (and [`reload_loaded_recursive`] /
//!   [`reload_document_recursive`]) validates all changed assets bottom-up in
//!   an isolated staging pass before mutating any live [`AssetHandle`],
//!   [`Evaluator`], or index entry. Port signature changes ([`LinkedError::PortsChanged`]),
//!   cycles, depth overflows, and parse errors fail closed without partial swaps.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::document::GraphDocument;
use crate::eval::Evaluator;
use crate::format;
use crate::graph::{Graph, NodeId, PortDir};
use crate::kind::{KindRegistry, NodeKind, PortDesc};
use crate::subgraph::{
    self, ASSET_PREFIX, AssetHandle, AssetSource, BaseKinds, Loaded, MAX_DEPTH, SubgraphError,
    check_asset_path,
};

/// Computes the deterministic lowercase 64-character FIPS 180-4 SHA-256 hex
/// digest of an asset's text content.
#[must_use]
pub fn asset_version(text: &str) -> String {
    foundation::sha256::sha256_hex(text.as_bytes())
}

/// Metadata for one linked asset instance node in the outer graph.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedInstance {
    /// Outer graph node ID.
    pub node: NodeId,
    /// Relative asset path (without the `asset/` prefix).
    pub path: String,
    /// Full node type name (`asset/<path>`).
    pub type_name: String,
    /// Recorded SHA-256 hex digest of the directly referenced asset.
    pub version: String,
}

/// Recorded state of one linked asset in the graph's transitive dependency closure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedAssetRecord {
    /// Relative asset path (without the `asset/` prefix).
    pub path: String,
    /// Recorded SHA-256 hex digest of this asset's text.
    pub version: String,
    /// Direct nested asset paths referenced by this asset, in first-seen order.
    pub direct_dependencies: Vec<String>,
    /// All transitive nested asset paths reachable from this asset (excluding itself).
    pub transitive_dependencies: BTreeSet<String>,
    /// Outer graph node IDs that directly instantiate this asset (empty for nested-only assets).
    pub direct_instances: Vec<NodeId>,
}

/// How a linked asset or instance became stale relative to the recorded snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StalenessKind {
    /// The asset's own text changed while its recorded nested dependencies did not.
    Direct,
    /// One or more nested (transitive) dependencies changed while this asset's own text did not.
    Transitive,
    /// Both this asset's own text and at least one recorded nested dependency changed.
    DirectAndTransitive,
}

/// One stale outer instance node reported by [`LinkedInstanceIndex::detect_staleness`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleInstance {
    pub node: NodeId,
    pub path: String,
    pub kind: StalenessKind,
    pub recorded_version: String,
    pub current_version: String,
    /// Nested (transitive) dependency paths whose recorded content changed, in bottom-up order.
    pub changed_dependencies: Vec<String>,
}

/// One stale asset in the transitive dependency closure reported by
/// [`LinkedInstanceIndex::detect_staleness`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaleAsset {
    pub path: String,
    pub kind: StalenessKind,
    /// `None` if this asset was newly introduced by an edited parent asset.
    pub recorded_version: Option<String>,
    pub current_version: String,
    /// Changed nested dependencies of this asset, in bottom-up order.
    pub changed_dependencies: Vec<String>,
}

/// Result of checking a [`LinkedInstanceIndex`] against an [`AssetSource`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StalenessReport {
    /// Stale assets in bottom-up dependency order (leaves before outer dependents).
    pub stale_assets: Vec<StaleAsset>,
    /// Stale outer graph instances in [`NodeId`] order.
    pub stale_instances: Vec<StaleInstance>,
}

impl StalenessReport {
    /// Returns `true` if any direct or transitive linked asset or instance is stale.
    #[must_use]
    pub fn is_stale(&self) -> bool {
        !self.stale_assets.is_empty() || !self.stale_instances.is_empty()
    }

    /// Returns outer instances whose own direct asset text changed.
    #[must_use]
    pub fn directly_stale_instances(&self) -> Vec<&StaleInstance> {
        self.stale_instances
            .iter()
            .filter(|inst| {
                matches!(
                    inst.kind,
                    StalenessKind::Direct | StalenessKind::DirectAndTransitive
                )
            })
            .collect()
    }

    /// Returns outer instances affected by a changed nested (transitive) asset.
    #[must_use]
    pub fn transitively_stale_instances(&self) -> Vec<&StaleInstance> {
        self.stale_instances
            .iter()
            .filter(|inst| {
                matches!(
                    inst.kind,
                    StalenessKind::Transitive | StalenessKind::DirectAndTransitive
                )
            })
            .collect()
    }

    /// Returns all stale outer instance node IDs.
    #[must_use]
    pub fn stale_node_ids(&self) -> BTreeSet<NodeId> {
        self.stale_instances.iter().map(|inst| inst.node).collect()
    }

    /// Returns stale asset paths in bottom-up dependency order.
    #[must_use]
    pub fn stale_asset_paths(&self) -> Vec<&str> {
        self.stale_assets
            .iter()
            .map(|asset| asset.path.as_str())
            .collect()
    }
}

/// Details about one asset whose exported port signature changed during reload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortsChangedInfo {
    /// Relative path of the asset whose ports changed.
    pub path: String,
    pub previous_inputs: Vec<PortDesc>,
    pub current_inputs: Vec<PortDesc>,
    pub previous_outputs: Vec<PortDesc>,
    pub current_outputs: Vec<PortDesc>,
    /// Outer graph instance nodes affected by this asset (direct and/or transitive),
    /// in deterministic [`NodeId`] order.
    pub affected_instances: Vec<NodeId>,
}

/// Errors produced by recursive linked-asset reload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkedError {
    /// Underlying subgraph error (cycle, depth overflow, bad path, missing asset,
    /// format error, invalid exports, duplicate instance keys, etc.).
    Subgraph(SubgraphError),
    /// One or more reloaded assets changed their port signatures. No live
    /// handles, evaluator caches, or index entries were modified.
    PortsChanged(Vec<PortsChangedInfo>),
    /// A stale asset referenced by the graph has no matching [`AssetHandle`]
    /// in the provided handle slice.
    MissingHandle { path: String },
}

impl From<SubgraphError> for LinkedError {
    fn from(error: SubgraphError) -> Self {
        Self::Subgraph(error)
    }
}

impl fmt::Display for LinkedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Subgraph(error) => write!(f, "{error}"),
            Self::PortsChanged(changes) => {
                let summary: Vec<String> = changes
                    .iter()
                    .map(|info| {
                        format!(
                            "{} (affected instances: {:?})",
                            info.path, info.affected_instances
                        )
                    })
                    .collect();
                write!(f, "linked asset ports changed: {}", summary.join(", "))
            }
            Self::MissingHandle { path } => {
                write!(f, "missing AssetHandle for stale linked asset: {path}")
            }
        }
    }
}

impl std::error::Error for LinkedError {}

/// Summary of a successful recursive linked-asset reload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReloadReport {
    /// All assets that changed (directly or transitively) and were reloaded,
    /// in bottom-up dependency order (leaves before outer dependents).
    pub reloaded_assets: Vec<String>,
    /// Direct outer-graph asset paths whose live handles were reloaded, in bottom-up order.
    pub reloaded_handles: Vec<String>,
    /// Outer graph instance node IDs invalidated by the reload, in [`NodeId`] order.
    pub invalidated_instances: Vec<NodeId>,
}

impl ReloadReport {
    /// Returns `true` if at least one asset was reloaded.
    #[must_use]
    pub fn any_reloaded(&self) -> bool {
        !self.reloaded_assets.is_empty()
    }
}

/// Index mapping outer graph instance nodes and their transitive nested
/// subgraph assets to relative asset paths and recorded SHA-256 content versions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedInstanceIndex {
    instances: BTreeMap<NodeId, LinkedInstance>,
    assets: BTreeMap<String, LinkedAssetRecord>,
    texts: BTreeMap<String, String>,
    bottom_up_order: Vec<String>,
    root_paths: Vec<String>,
}

impl LinkedInstanceIndex {
    /// Scans `graph` for `asset/*` instance nodes and walks their transitive
    /// nested subgraph dependencies via `source`.
    ///
    /// Enforces [`subgraph::check_asset_path`], cycle rejection
    /// ([`SubgraphError::Recursion`]), and nesting depth [`MAX_DEPTH`]
    /// ([`SubgraphError::TooDeep`]).
    pub fn scan(graph: &Graph, source: &dyn AssetSource) -> Result<Self, SubgraphError> {
        let GraphInstances {
        root_paths,
        direct_by_path,
    } = collect_graph_instances(graph)?;
        let closure = walk_closure(&root_paths, source)?;
        Ok(Self::from_closure(root_paths, direct_by_path, closure))
    }

    fn from_closure(
        root_paths: Vec<String>,
        direct_by_path: BTreeMap<String, Vec<NodeId>>,
        closure: Closure,
    ) -> Self {
        let mut assets = BTreeMap::new();
        let mut transitive_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        for path in &closure.bottom_up_order {
            let text = closure
                .texts
                .get(path)
                .expect("closure text present for ordered path");
            let direct_dependencies = closure
                .direct_children
                .get(path)
                .cloned()
                .unwrap_or_default();
            let mut transitive_dependencies = BTreeSet::new();
            for child in &direct_dependencies {
                transitive_dependencies.insert(child.clone());
                if let Some(child_deps) = transitive_map.get(child) {
                    transitive_dependencies.extend(child_deps.iter().cloned());
                }
            }
            let direct_instances = direct_by_path.get(path).cloned().unwrap_or_default();
            let version = asset_version(text);
            transitive_map.insert(path.clone(), transitive_dependencies.clone());
            assets.insert(
                path.clone(),
                LinkedAssetRecord {
                    path: path.clone(),
                    version,
                    direct_dependencies,
                    transitive_dependencies,
                    direct_instances,
                },
            );
        }

        let mut instances = BTreeMap::new();
        for (path, nodes) in &direct_by_path {
            let version = assets
                .get(path)
                .expect("direct root path present in closure")
                .version
                .clone();
            let type_name = format!("{ASSET_PREFIX}{path}");
            for &node in nodes {
                instances.insert(
                    node,
                    LinkedInstance {
                        node,
                        path: path.clone(),
                        type_name: type_name.clone(),
                        version: version.clone(),
                    },
                );
            }
        }

        Self {
            instances,
            assets,
            texts: closure.texts,
            bottom_up_order: closure.bottom_up_order,
            root_paths,
        }
    }

    /// Iterates over all direct linked instance nodes in the outer graph, in [`NodeId`] order.
    pub fn instances(&self) -> impl Iterator<Item = &LinkedInstance> + '_ {
        self.instances.values()
    }

    /// Returns the recorded linked instance metadata for `node`, if it is a linked instance.
    #[must_use]
    pub fn instance(&self, node: NodeId) -> Option<&LinkedInstance> {
        self.instances.get(&node)
    }

    /// Returns the number of direct linked instance nodes in the outer graph.
    #[must_use]
    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }

    /// Returns the recorded asset metadata for `path` (direct or nested).
    #[must_use]
    pub fn asset(&self, path: &str) -> Option<&LinkedAssetRecord> {
        self.assets.get(path)
    }

    /// Iterates over all recorded assets (direct and nested) in lexicographic path order.
    pub fn assets(&self) -> impl Iterator<Item = &LinkedAssetRecord> + '_ {
        self.assets.values()
    }

    /// Returns the total number of distinct assets (direct + nested) in the closure.
    #[must_use]
    pub fn asset_count(&self) -> usize {
        self.assets.len()
    }

    /// Returns the recorded SHA-256 hex digest for `path`, if tracked.
    #[must_use]
    pub fn version_of(&self, path: &str) -> Option<&str> {
        self.assets.get(path).map(|record| record.version.as_str())
    }

    /// Returns all tracked asset paths in bottom-up dependency order (leaves first).
    #[must_use]
    pub fn bottom_up_order(&self) -> &[String] {
        &self.bottom_up_order
    }

    /// Returns outer graph node IDs directly instantiating `path`.
    #[must_use]
    pub fn direct_instances_for_asset(&self, path: &str) -> &[NodeId] {
        self.assets
            .get(path)
            .map_or(&[], |record| record.direct_instances.as_slice())
    }

    /// Returns all outer graph node IDs affected by `path` (both direct
    /// instances of `path` and outer instances that transitively depend on `path`),
    /// in deterministic [`NodeId`] order.
    #[must_use]
    pub fn instances_for_asset(&self, path: &str) -> Vec<NodeId> {
        let mut nodes = BTreeSet::new();
        if let Some(record) = self.assets.get(path) {
            nodes.extend(record.direct_instances.iter().copied());
        }
        for record in self.assets.values() {
            if record.transitive_dependencies.contains(path) {
                nodes.extend(record.direct_instances.iter().copied());
            }
        }
        nodes.into_iter().collect()
    }

    /// Re-reads tracked root assets and their current transitive dependencies
    /// from `source` and reports both directly stale and transitively stale
    /// assets and outer instances.
    ///
    /// Fails closed on bad paths, missing assets, cycles ([`SubgraphError::Recursion`]),
    /// and depth overflow ([`SubgraphError::TooDeep`]).
    pub fn detect_staleness(&self, source: &dyn AssetSource) -> Result<StalenessReport, SubgraphError> {
        let closure = walk_closure(&self.root_paths, source)?;
        Ok(self.diff_closure(&closure))
    }

    fn diff_closure(&self, closure: &Closure) -> StalenessReport {
        let mut current_versions = BTreeMap::new();
        for (path, text) in &closure.texts {
            current_versions.insert(path.clone(), asset_version(text));
        }

        // Assets whose own recorded text changed (existed previously and hash differs).
        let mut directly_changed: BTreeSet<String> = BTreeSet::new();
        // Assets newly introduced by an edited parent (not present in recorded snapshot).
        let mut newly_added: BTreeSet<String> = BTreeSet::new();
        for (path, cur_ver) in &current_versions {
            match self.assets.get(path) {
                Some(old) if old.version != *cur_ver => {
                    directly_changed.insert(path.clone());
                }
                None => {
                    newly_added.insert(path.clone());
                }
                _ => {}
            }
        }

        // Compute changed transitive dependencies bottom-up (ordered bottom-up).
        let mut changed_deps_by_asset: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut stale_assets = Vec::new();
        let mut stale_asset_map: BTreeMap<String, StaleAsset> = BTreeMap::new();

        for path in &closure.bottom_up_order {
            let direct_children = closure
                .direct_children
                .get(path)
                .map_or(&[][..], Vec::as_slice);

            let mut changed_dep_set = BTreeSet::new();
            for child in direct_children {
                if directly_changed.contains(child) {
                    changed_dep_set.insert(child.clone());
                }
                if let Some(child_changed) = changed_deps_by_asset.get(child) {
                    changed_dep_set.extend(child_changed.iter().cloned());
                }
            }

            // Preserve bottom-up order for changed_dependencies.
            let changed_deps: Vec<String> = closure
                .bottom_up_order
                .iter()
                .filter(|candidate| changed_dep_set.contains(*candidate))
                .cloned()
                .collect();
            changed_deps_by_asset.insert(path.clone(), changed_deps.clone());

            let self_changed = directly_changed.contains(path) || newly_added.contains(path);
            let deps_changed = !changed_deps.is_empty();
            if self_changed || deps_changed {
                let kind = match (self_changed, deps_changed) {
                    (true, false) => StalenessKind::Direct,
                    (false, true) => StalenessKind::Transitive,
                    (true, true) => StalenessKind::DirectAndTransitive,
                    (false, false) => unreachable!(),
                };
                let stale = StaleAsset {
                    path: path.clone(),
                    kind,
                    recorded_version: self.assets.get(path).map(|r| r.version.clone()),
                    current_version: current_versions[path].clone(),
                    changed_dependencies: changed_deps,
                };
                stale_asset_map.insert(path.clone(), stale.clone());
                stale_assets.push(stale);
            }
        }

        let mut stale_instances = Vec::new();
        for inst in self.instances.values() {
            if let Some(stale) = stale_asset_map.get(&inst.path) {
                stale_instances.push(StaleInstance {
                    node: inst.node,
                    path: inst.path.clone(),
                    kind: stale.kind,
                    recorded_version: inst.version.clone(),
                    current_version: stale.current_version.clone(),
                    changed_dependencies: stale.changed_dependencies.clone(),
                });
            }
        }

        StalenessReport {
            stale_assets,
            stale_instances,
        }
    }
}

/// Reloads all stale linked assets (direct and transitive) in bottom-up
/// dependency order.
///
/// Validation is strictly atomic: all stale assets and their transitive
/// dependencies are validated in a staging pass before any live
/// [`AssetHandle`], [`Evaluator`], or [`LinkedInstanceIndex`] is mutated.
/// If any asset has a port-signature change ([`LinkedError::PortsChanged`]),
/// cycle, depth overflow, or format error, the graph, handles, evaluator, and
/// index remain intact and evaluable with their previous asset definitions.
pub fn reload_linked_recursive(
    index: &mut LinkedInstanceIndex,
    graph: &Graph,
    assets: &[AssetHandle],
    evaluator: &mut Evaluator,
    source: &dyn AssetSource,
    base: BaseKinds<'_>,
) -> Result<ReloadReport, LinkedError> {
    let plan = prepare_reload_plan(index, graph, Some(assets), source, base)?;
    let Some(plan) = plan else {
        return Ok(ReloadReport::default());
    };

    // Resolve handles for every stale direct asset BEFORE mutating anything.
    let mut handles_by_path: BTreeMap<&str, Vec<&AssetHandle>> = BTreeMap::new();
    for handle in assets {
        handles_by_path
            .entry(handle.path())
            .or_default()
            .push(handle);
    }

    let mut targets: Vec<(&str, Vec<&AssetHandle>)> = Vec::with_capacity(plan.stale_direct_paths.len());
    for path in &plan.stale_direct_paths {
        let Some(handles) = handles_by_path.get(path.as_str()) else {
            return Err(LinkedError::MissingHandle { path: path.clone() });
        };
        targets.push((path.as_str(), handles.clone()));
    }

    // Commit phase: reload direct handles in bottom-up order against the
    // frozen snapshot so TOCTOU edits on disk cannot break atomicity.
    let new_snapshot = SnapshotSource(&plan.new_index.texts);
    let old_snapshot = SnapshotSource(&index.texts);
    let mut committed: Vec<&AssetHandle> = Vec::new();

    for (_path, handles) in targets {
        for handle in handles {
            if let Err(err) = subgraph::reload_asset(handle, &new_snapshot, graph, evaluator) {
                // Best-effort rollback of any handles already swapped if a
                // handle had a mismatched base registry relative to `base`.
                for prev in committed.into_iter().rev() {
                    let _ = subgraph::reload_asset(prev, &old_snapshot, graph, evaluator);
                }
                return Err(LinkedError::Subgraph(err));
            }
            committed.push(handle);
        }
    }

    *index = plan.new_index;
    Ok(plan.report)
}

/// Convenience wrapper around [`reload_linked_recursive`] for a [`Loaded`] graph bundle.
pub fn reload_loaded_recursive(
    index: &mut LinkedInstanceIndex,
    loaded: &Loaded,
    evaluator: &mut Evaluator,
    source: &dyn AssetSource,
    base: BaseKinds<'_>,
) -> Result<ReloadReport, LinkedError> {
    reload_linked_recursive(
        index,
        &loaded.graph,
        &loaded.assets,
        evaluator,
        source,
        base,
    )
}

/// Reloads all stale linked assets (direct and transitive) into a [`GraphDocument`].
///
/// Performs the same bottom-up staging validation, cycle/depth checks, and
/// atomic [`LinkedError::PortsChanged`] reporting as [`reload_linked_recursive`].
/// Leaves `document` and `index` untouched when nothing is stale or when
/// validation fails.
///
/// When at least one asset is stale and valid, [`GraphDocument::reload`]
/// rebuilds the document session cleanly (which resets evaluator caches and
/// undo history).
pub fn reload_document_recursive(
    index: &mut LinkedInstanceIndex,
    document: &mut GraphDocument,
    source: &dyn AssetSource,
    base: BaseKinds<'_>,
) -> Result<ReloadReport, LinkedError> {
    let plan = prepare_reload_plan(index, document.graph(), None, source, base)?;
    let Some(plan) = plan else {
        return Ok(ReloadReport::default());
    };

    let doc_text = document.write()?;
    let new_snapshot = SnapshotSource(&plan.new_index.texts);
    document.reload(&doc_text, &new_snapshot, base)?;
    *index = plan.new_index;
    Ok(plan.report)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

struct SnapshotSource<'a>(&'a BTreeMap<String, String>);

impl AssetSource for SnapshotSource<'_> {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        check_asset_path(path)?;
        self.0
            .get(path)
            .cloned()
            .ok_or_else(|| SubgraphError::MissingAsset { path: path.into() })
    }
}

struct Closure {
    bottom_up_order: Vec<String>,
    texts: BTreeMap<String, String>,
    direct_children: BTreeMap<String, Vec<String>>,
}

struct Frame {
    path: String,
    children: std::vec::IntoIter<String>,
}

struct PortSignature {
    inputs: Vec<PortDesc>,
    outputs: Vec<PortDesc>,
}

struct PortChangeRecord {
    previous_inputs: Vec<PortDesc>,
    current_inputs: Vec<PortDesc>,
    previous_outputs: Vec<PortDesc>,
    current_outputs: Vec<PortDesc>,
}

struct ReloadPlan {
    new_index: LinkedInstanceIndex,
    stale_direct_paths: Vec<String>,
    report: ReloadReport,
}

struct GraphInstances {
    root_paths: Vec<String>,
    direct_by_path: BTreeMap<String, Vec<NodeId>>,
}

fn collect_graph_instances(graph: &Graph) -> Result<GraphInstances, SubgraphError> {
    let mut root_paths = Vec::new();
    let mut seen_roots = BTreeSet::new();
    let mut direct_by_path: BTreeMap<String, Vec<NodeId>> = BTreeMap::new();

    for (id, node) in graph.nodes() {
        if let Some(path) = node.type_name.strip_prefix(ASSET_PREFIX) {
            check_asset_path(path)?;
            if seen_roots.insert(path.to_owned()) {
                root_paths.push(path.to_owned());
            }
            direct_by_path.entry(path.to_owned()).or_default().push(id);
        }
    }
    Ok(GraphInstances {
        root_paths,
        direct_by_path,
    })
}

// Matches `subgraph::node_types` and `subgraph::references` so dependency
// extraction is identical to `subgraph.rs`.
fn node_types(text: &str) -> impl Iterator<Item = &str> {
    text.split_terminator('\n')
        .skip_while(|line| *line != "nodes")
        .skip(1)
        .take_while(|line| *line != "edges")
        .filter_map(|line| line.split(',').nth(1))
}

fn references(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for name in node_types(text) {
        if let Some(path) = name.strip_prefix(ASSET_PREFIX)
            && seen.insert(path.to_owned())
        {
            result.push(path.to_owned());
        }
    }
    result
}

// Iterative postorder dependency walk matching `subgraph::detect`'s exact
// path, cycle, and chain-dependent depth semantics.
fn walk_closure(roots: &[String], source: &dyn AssetSource) -> Result<Closure, SubgraphError> {
    let mut bottom_up_order = Vec::new();
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    let mut direct_children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut emitted = BTreeSet::new();

    for root in roots {
        let mut pending = Some(root.clone());
        let mut stack: Vec<Frame> = Vec::new();
        loop {
            if let Some(path) = pending.take() {
                check_asset_path(&path)?;
                let mut chain: Vec<_> = stack.iter().map(|f| f.path.clone()).collect();
                chain.push(path.clone());
                if stack.iter().any(|f| f.path == path) {
                    return Err(SubgraphError::Recursion { chain });
                }
                if chain.len() > MAX_DEPTH {
                    return Err(SubgraphError::TooDeep { chain });
                }
                let children = match direct_children.get(&path) {
                    Some(children) => children.clone(),
                    None => {
                        let text = source.read(&path)?;
                        let children = references(&text);
                        texts.insert(path.clone(), text);
                        direct_children.insert(path.clone(), children.clone());
                        children
                    }
                };
                stack.push(Frame {
                    path,
                    children: children.into_iter(),
                });
            }
            let Some(frame) = stack.last_mut() else {
                break;
            };
            if let Some(child) = frame.children.next() {
                pending = Some(child);
            } else {
                let frame = stack.pop().expect("frame just inspected");
                if emitted.insert(frame.path.clone()) {
                    bottom_up_order.push(frame.path);
                }
            }
        }
    }

    Ok(Closure {
        bottom_up_order,
        texts,
        direct_children,
    })
}

fn collect_previous_direct_ports(
    graph: &Graph,
    assets: Option<&[AssetHandle]>,
) -> BTreeMap<String, PortSignature> {
    let mut ports = BTreeMap::new();
    if let Some(handles) = assets {
        for handle in handles {
            ports.insert(
                handle.path().to_owned(),
                PortSignature {
                    inputs: handle.inputs().to_vec(),
                    outputs: handle.outputs().to_vec(),
                },
            );
        }
    }
    for (_, node) in graph.nodes() {
        if let Some(path) = node.type_name.strip_prefix(ASSET_PREFIX) {
            ports
                .entry(path.to_owned())
                .or_insert_with(|| PortSignature {
                    inputs: node.inputs.clone(),
                    outputs: node.outputs.clone(),
                });
        }
    }
    ports
}

fn previous_ports_for(
    path: &str,
    direct_ports: &BTreeMap<String, PortSignature>,
    old_texts: &BTreeMap<String, String>,
    base: BaseKinds<'_>,
) -> Result<Option<PortSignature>, SubgraphError> {
    if let Some(sig) = direct_ports.get(path) {
        return Ok(Some(PortSignature {
            inputs: sig.inputs.clone(),
            outputs: sig.outputs.clone(),
        }));
    }
    if !old_texts.contains_key(path) {
        return Ok(None);
    }
    let old_source = SnapshotSource(old_texts);
    let mut tmp_reg = KindRegistry::new();
    let handle = subgraph::load_asset(path, &old_source, base, &mut tmp_reg)?;
    Ok(Some(PortSignature {
        inputs: handle.inputs().to_vec(),
        outputs: handle.outputs().to_vec(),
    }))
}

fn check_adapted_parent_inputs(
    parent_text: &str,
    direct_children: &[String],
    changed_input_children: &BTreeSet<String>,
    snapshot: &SnapshotSource<'_>,
    base: BaseKinds<'_>,
) -> Result<Vec<String>, SubgraphError> {
    let mut registry = KindRegistry::new();
    base(&mut registry).map_err(SubgraphError::Kind)?;
    for child in direct_children {
        subgraph::load_asset(child, snapshot, base, &mut registry)?;
    }
    let parent_graph = format::parse(parent_text, &registry).map_err(|error| {
        SubgraphError::Format {
            path: String::new(),
            error,
        }
    })?;
    let exported_inputs: BTreeSet<(NodeId, &str)> = parent_graph
        .exports()
        .values()
        .filter(|e| e.dir == PortDir::Input)
        .map(|e| (e.node, e.port.as_str()))
        .collect();

    let mut broken = BTreeSet::new();
    for (node_id, node) in parent_graph.nodes() {
        if let Some(child_path) = node.type_name.strip_prefix(ASSET_PREFIX)
            && changed_input_children.contains(child_path)
        {
            for input in &node.inputs {
                if parent_graph.source_of(node_id, &input.name).is_none()
                    && !exported_inputs.contains(&(node_id, input.name.as_str()))
                {
                    broken.insert(child_path.to_owned());
                }
            }
        }
    }
    Ok(broken.into_iter().collect())
}

fn prepare_reload_plan(
    index: &LinkedInstanceIndex,
    graph: &Graph,
    assets: Option<&[AssetHandle]>,
    source: &dyn AssetSource,
    base: BaseKinds<'_>,
) -> Result<Option<ReloadPlan>, LinkedError> {
    let GraphInstances {
        root_paths,
        direct_by_path,
    } = collect_graph_instances(graph)?;
    let closure = walk_closure(&root_paths, source)?;

    // Determine which assets are stale relative to the recorded snapshot.
    let mut directly_changed: BTreeSet<String> = BTreeSet::new();
    let mut newly_added: BTreeSet<String> = BTreeSet::new();
    for (path, text) in &closure.texts {
        let cur_ver = asset_version(text);
        match index.assets.get(path) {
            Some(old) if old.version != cur_ver => {
                directly_changed.insert(path.clone());
            }
            None => {
                newly_added.insert(path.clone());
            }
            _ => {}
        }
    }

    let mut stale_set: BTreeSet<String> = BTreeSet::new();
    let mut stale_bottom_up: Vec<String> = Vec::new();
    for path in &closure.bottom_up_order {
        let self_changed = directly_changed.contains(path) || newly_added.contains(path);
        let child_stale = closure
            .direct_children
            .get(path)
            .is_some_and(|children| children.iter().any(|c| stale_set.contains(c)));
        if self_changed || child_stale {
            stale_set.insert(path.clone());
            stale_bottom_up.push(path.clone());
        }
    }

    if stale_bottom_up.is_empty() {
        return Ok(None);
    }

    let new_index = LinkedInstanceIndex::from_closure(root_paths, direct_by_path.clone(), closure);
    let new_snapshot = SnapshotSource(&new_index.texts);
    let previous_direct_ports = collect_previous_direct_ports(graph, assets);

    // Bottom-up staging validation:
    // - `port_changes`: every asset whose exported ports differ from its previous signature.
    // - `broken_by`: maps an asset path to the root-cause port-changed asset path(s)
    //   that made it incompatible, propagating upward to outer instances.
    // - `fatal_causes`: maps a port-changed asset path to the set of broken outer
    //   asset paths (or itself if directly instantiated in `graph`).
    let mut port_changes: BTreeMap<String, PortChangeRecord> = BTreeMap::new();
    let mut broken_by: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut fatal_affected_outer_assets: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for path in &stale_bottom_up {
        let direct_children = new_index
            .assets
            .get(path)
            .map_or(&[][..], |r| r.direct_dependencies.as_slice());

        // Propagate any already-broken child causes upward so outer assets
        // report the true root-cause port change rather than a cascade parse error.
        let mut inherited_causes = BTreeSet::new();
        for child in direct_children {
            if let Some(causes) = broken_by.get(child) {
                inherited_causes.extend(causes.iter().cloned());
            }
        }
        if !inherited_causes.is_empty() {
            broken_by.insert(path.clone(), inherited_causes.clone());
            if direct_by_path.contains_key(path) {
                for cause in inherited_causes {
                    fatal_affected_outer_assets
                        .entry(cause)
                        .or_default()
                        .insert(path.clone());
                }
            }
            continue;
        }

        let direct_port_changed_children: Vec<String> = direct_children
            .iter()
            .filter(|child| port_changes.contains_key(*child))
            .cloned()
            .collect();

        let self_edited = directly_changed.contains(path) || newly_added.contains(path);

        // If this parent's own text did NOT change, any port change in a direct
        // child leaves this parent referencing the old signature.
        if !self_edited && !direct_port_changed_children.is_empty() {
            let causes: BTreeSet<String> = direct_port_changed_children.into_iter().collect();
            broken_by.insert(path.clone(), causes.clone());
            if direct_by_path.contains_key(path) {
                for cause in causes {
                    fatal_affected_outer_assets
                        .entry(cause)
                        .or_default()
                        .insert(path.clone());
                }
            }
            continue;
        }

        // Stage-build this asset using subgraph's own full validation pipeline
        // (detect + cycle + depth + parse + asset_rule + unique_keys + interface).
        let mut tmp_reg = KindRegistry::new();
        let staged = match subgraph::load_asset(path, &new_snapshot, base, &mut tmp_reg) {
            Ok(handle) => handle,
            Err(SubgraphError::Format { .. }) if !direct_port_changed_children.is_empty() => {
                // Parent was edited too, but still fails to parse against its
                // child's changed port signature. Report the child's PortsChanged.
                let causes: BTreeSet<String> = direct_port_changed_children.into_iter().collect();
                broken_by.insert(path.clone(), causes.clone());
                if direct_by_path.contains_key(path) {
                    for cause in causes {
                        fatal_affected_outer_assets
                            .entry(cause)
                            .or_default()
                            .insert(path.clone());
                    }
                }
                continue;
            }
            Err(err) => return Err(LinkedError::Subgraph(err)),
        };

        // If a child changed its inputs and this parent adapted its text, verify
        // that every inner instance of that child still has all inputs bound.
        let changed_input_children: BTreeSet<String> = direct_port_changed_children
            .iter()
            .filter(|child| {
                port_changes
                    .get(*child)
                    .is_some_and(|rec| rec.previous_inputs != rec.current_inputs)
            })
            .cloned()
            .collect();
        if !changed_input_children.is_empty() {
            let parent_text = &new_index.texts[path];
            let broken_children = check_adapted_parent_inputs(
                parent_text,
                direct_children,
                &changed_input_children,
                &new_snapshot,
                base,
            )?;
            if !broken_children.is_empty() {
                let causes: BTreeSet<String> = broken_children.into_iter().collect();
                broken_by.insert(path.clone(), causes.clone());
                if direct_by_path.contains_key(path) {
                    for cause in causes {
                        fatal_affected_outer_assets
                            .entry(cause)
                            .or_default()
                            .insert(path.clone());
                    }
                }
                continue;
            }
        }

        // Compare this asset's staged port signature against its previous one.
        if let Some(prev) = previous_ports_for(path, &previous_direct_ports, &index.texts, base)? {
            let cur_inputs = staged.inputs().to_vec();
            let cur_outputs = staged.outputs().to_vec();
            if prev.inputs != cur_inputs || prev.outputs != cur_outputs {
                port_changes.insert(
                    path.clone(),
                    PortChangeRecord {
                        previous_inputs: prev.inputs,
                        current_inputs: cur_inputs,
                        previous_outputs: prev.outputs,
                        current_outputs: cur_outputs,
                    },
                );
                if direct_by_path.contains_key(path) {
                    fatal_affected_outer_assets
                        .entry(path.clone())
                        .or_default()
                        .insert(path.clone());
                }
            }
        }
    }

    if !fatal_affected_outer_assets.is_empty() {
        let mut reports = Vec::with_capacity(fatal_affected_outer_assets.len());
        for (cause_path, outer_assets) in fatal_affected_outer_assets {
            let rec = port_changes
                .remove(&cause_path)
                .expect("fatal port change has recorded signature diff");
            let mut affected = BTreeSet::new();
            for outer_asset in outer_assets {
                if let Some(nodes) = direct_by_path.get(&outer_asset) {
                    affected.extend(nodes.iter().copied());
                }
            }
            reports.push(PortsChangedInfo {
                path: cause_path,
                previous_inputs: rec.previous_inputs,
                current_inputs: rec.current_inputs,
                previous_outputs: rec.previous_outputs,
                current_outputs: rec.current_outputs,
                affected_instances: affected.into_iter().collect(),
            });
        }
        return Err(LinkedError::PortsChanged(reports));
    }

    let stale_direct_paths: Vec<String> = stale_bottom_up
        .iter()
        .filter(|path| direct_by_path.contains_key(*path))
        .cloned()
        .collect();

    let mut invalidated = BTreeSet::new();
    for path in &stale_direct_paths {
        if let Some(nodes) = direct_by_path.get(path) {
            invalidated.extend(nodes.iter().copied());
        }
    }

    let report = ReloadReport {
        reloaded_assets: stale_bottom_up,
        reloaded_handles: stale_direct_paths.clone(),
        invalidated_instances: invalidated.into_iter().collect(),
    };

    Ok(Some(ReloadPlan {
        new_index,
        stale_direct_paths,
        report,
    }))
}
