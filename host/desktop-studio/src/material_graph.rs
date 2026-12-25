//! Host script adapter for bounded hero image documents, named graph/group
//! libraries, and linked reusable subgraphs. A draft may be incomplete, but
//! only a fully wired, validated graph can be assigned.
use crate::agent_studio_tools::access::is_link;
use crate::{
    DesktopStudioApp, ProceduralTextureGraph,
    graph_kinds_host::{MathGraph, registry_listing},
    modes_ui::resolve_scratch_file,
    session::{SOURCE, StudioSessionData},
};
use nodegraph::{
    document::GraphDocument,
    graph::{Graph, NodeId, Position},
    kind::KindRegistry,
    kinds::image,
    linked::{LinkedInstanceIndex, asset_version},
    subgraph::{ASSET_PREFIX, AssetSource, SubgraphError},
    value::Value,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const EMPTY: &str = "schema=1\nkind=graph\nnodes\nedges\n";
pub(super) const MAX_NODES: usize = 64;
pub(super) const MAX_BYTES: usize = 16 * 1024;
const MAX_NAME_LEN: usize = 64;
/// Project document holding the saved `math_graph_*` graph.
pub(crate) const MATH_GRAPH_DOC: &str = "math_graph";

thread_local! {
    static ACTIVE_LIBRARY_DIR: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

pub(crate) fn set_active_library_dir(dir: Option<PathBuf>) {
    ACTIVE_LIBRARY_DIR.with(|slot| *slot.borrow_mut() = dir);
}

pub(crate) fn active_library_dir() -> PathBuf {
    ACTIVE_LIBRARY_DIR.with(|slot| {
        slot.borrow()
            .clone()
            .unwrap_or_else(|| resolve_scratch_file("material_library"))
    })
}

struct NoAssets;
impl AssetSource for NoAssets {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        Err(SubgraphError::MissingAsset { path: path.into() })
    }
}

pub(crate) fn regular_library_dir(dir: &Path) -> bool {
    dir.symlink_metadata()
        .is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
}

struct LibraryAssetSource<'a> {
    dir: &'a Path,
}

impl AssetSource for LibraryAssetSource<'_> {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        let stem = path
            .strip_suffix(".bsg")
            .ok_or_else(|| SubgraphError::BadPath { path: path.into() })?;
        if validate_library_name(stem).is_err() {
            return Err(SubgraphError::BadPath { path: path.into() });
        }
        if !regular_library_dir(self.dir) {
            return Err(SubgraphError::Io {
                path: path.into(),
                message: "material library must be a regular directory".into(),
            });
        }
        let file_path = self.dir.join(path);
        match file_path.symlink_metadata() {
            Ok(meta) if meta.is_file() && !is_link(&meta) => {}
            Ok(_) => {
                return Err(SubgraphError::Io {
                    path: path.into(),
                    message: "linked group must be a regular file".into(),
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(SubgraphError::MissingAsset { path: path.into() });
            }
            Err(error) => {
                return Err(SubgraphError::Io {
                    path: path.into(),
                    message: error.to_string(),
                });
            }
        }
        let mut text = String::new();
        File::open(&file_path)
            .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
            .map_err(|error| SubgraphError::Io {
                path: path.into(),
                message: error.to_string(),
            })?;
        if text.len() > MAX_BYTES {
            return Err(SubgraphError::Io {
                path: path.into(),
                message: "linked group exceeds 16 KiB limit".into(),
            });
        }
        if !text.starts_with("schema=1\nkind=subgraph\nnodes\n") {
            return Err(SubgraphError::NotAsset { path: path.into() });
        }
        Ok(text)
    }
}

/// Loaded graph documents keep their registered asset implementations across
/// edits and undo. A fresh inspection must never bless different on-disk bytes
/// as the implementations already in use.
pub(crate) type GroupVersions = BTreeMap<String, String>;

#[derive(Default)]
pub(crate) struct LinkedBaseline {
    live: GroupVersions,
    pub(crate) draft: GroupVersions,
    scan: Option<LinkedScan>,
}

struct LinkedScan {
    revision: ScanRevision,
    index: LinkedInstanceIndex,
}

#[derive(PartialEq)]
struct ScanRevision {
    project: Option<PathBuf>,
    library: PathBuf,
    generation: u64,
    draft: bool,
    version: u64,
    text: String,
}

/// Use the same bytes for preflight, kind registration and version capture.
/// Each snapshot lives for one operation. Only digests survive adoption.
struct LibrarySnapshot<'a> {
    source: LibraryAssetSource<'a>,
    expected: Option<&'a GroupVersions>,
    texts: RefCell<BTreeMap<String, String>>,
}

impl<'a> LibrarySnapshot<'a> {
    fn new(dir: &'a Path, expected: Option<&'a GroupVersions>) -> Self {
        Self {
            source: LibraryAssetSource { dir },
            expected,
            texts: RefCell::default(),
        }
    }

    fn into_versions(self) -> GroupVersions {
        self.texts
            .into_inner()
            .into_iter()
            .map(|(path, text)| (path, asset_version(&text)))
            .collect()
    }
}

/// Use the same checked reader for expansion, nested registration and unlink.
pub(crate) fn library_snapshot(dir: &Path) -> impl AssetSource + '_ {
    LibrarySnapshot::new(dir, None)
}

impl AssetSource for LibrarySnapshot<'_> {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        if let Some(text) = self.texts.borrow().get(path) {
            return Ok(text.clone());
        }
        let text = self.source.read(path)?;
        if let Some(version) = self.expected.and_then(|known| known.get(path))
            && *version != asset_version(&text)
        {
            return Err(SubgraphError::Io {
                path: path.into(),
                message: "linked group changed. Use graph_reload to accept the new version".into(),
            });
        }
        self.texts
            .borrow_mut()
            .insert(path.to_owned(), text.clone());
        Ok(text)
    }
}

struct OverlayAssetSource<'a> {
    override_path: &'a str,
    override_text: &'a str,
    base: &'a dyn AssetSource,
}

impl AssetSource for OverlayAssetSource<'_> {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        if path == self.override_path {
            return Ok(self.override_text.to_owned());
        }
        self.base.read(path)
    }
}

fn is_reserved_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

fn is_legacy_slot_name(name: &str) -> bool {
    name.strip_prefix("material-")
        .is_some_and(|suffix| suffix.len() == 2 && suffix.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn validate_library_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(format!(
            "invalid library name '{name}': expected 1..={MAX_NAME_LEN} characters"
        ));
    }
    if name.starts_with('-')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "invalid library name '{name}': use ASCII letters, digits, '_' or '-'"
        ));
    }
    if is_reserved_name(name) {
        return Err(format!("invalid library name '{name}': reserved name"));
    }
    Ok(())
}

fn validate_graph_name(name: &str) -> Result<(), String> {
    validate_library_name(name)?;
    if is_legacy_slot_name(name) {
        return Err(format!("'{name}' is reserved for legacy numbered slots"));
    }
    Ok(())
}

fn kind(name: &str) -> Result<(), String> {
    match name {
        "image.solid" | "image.gradient" | "image.invert" | "image.add" | "image.multiply"
        | "image.threshold" | "image.blur" | "image.blend" => Ok(()),
        _ => Err(format!("unsupported hero node kind {name}")),
    }
}

fn validate_asset_ref(type_name: &str) -> Result<&str, String> {
    let path = type_name
        .strip_prefix(ASSET_PREFIX)
        .ok_or_else(|| format!("unsupported hero node kind {type_name}"))?;
    let stem = path
        .strip_suffix(".bsg")
        .ok_or_else(|| format!("invalid linked group reference {type_name}"))?;
    validate_library_name(stem)?;
    Ok(path)
}

fn has_asset_refs(text: &str) -> bool {
    text.lines().any(|line| {
        line.split(',')
            .nth(1)
            .is_some_and(|node_kind| node_kind.starts_with(ASSET_PREFIX))
    })
}

fn id(s: &str) -> Result<NodeId, String> {
    s.parse::<u64>()
        .ok()
        .filter(|v| *v < MAX_NODES as u64)
        .map(NodeId)
        .ok_or_else(|| format!("invalid or out-of-range graph node ID {s}"))
}

fn scalar(s: &str) -> Result<Value, String> {
    s.parse()
        .ok()
        .filter(|f| (0.0..=1.0).contains(f))
        .map(Value::F64)
        .ok_or_else(|| "expected graph parameter in [0,1]".into())
}

fn slot(s: &str) -> Result<u8, String> {
    s.parse::<u8>()
        .ok()
        .filter(|v| (1..=99).contains(v))
        .ok_or_else(|| format!("invalid material slot {s} (expected 1..=99)"))
}

/// Phase 1 of a project load: parse and validate the saved math graph, if any.
pub(crate) fn prepare_math_graph(data: &StudioSessionData) -> Result<Option<MathGraph>, String> {
    data.studio_doc(MATH_GRAPH_DOC)
        .map(MathGraph::open)
        .transpose()
        .map_err(|e| format!("project document '{MATH_GRAPH_DOC}' invalid: {e}"))
}

fn coord(s: &str) -> Result<f32, String> {
    s.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| "invalid node position".into())
}

fn next_free_position(g: &Graph) -> Result<Position, String> {
    (0..MAX_NODES)
        .map(|i| Position {
            x: ((i % 4) * 212) as f32,
            y: ((i / 4) * 112) as f32,
        })
        .find(|&pos| !g.nodes().any(|(_, node)| node.position == pos))
        .ok_or_else(|| format!("hero graph limit is {MAX_NODES} nodes"))
}

fn read_regular_bounded(path: &Path, label: &str) -> Result<String, String> {
    let meta = path
        .symlink_metadata()
        .map_err(|e| format!("cannot read {label}: {e}"))?;
    if !meta.is_file() || is_link(&meta) {
        return Err(format!("{label} must be a regular file"));
    }
    let mut text = String::new();
    File::open(path)
        .and_then(|file| file.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
        .map_err(|e| format!("cannot read {label}: {e}"))?;
    if text.len() > MAX_BYTES {
        return Err(format!("{label} exceeds 16 KiB limit"));
    }
    Ok(text)
}

fn write_regular_atomic(path: &Path, text: &str) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if text.len() > MAX_BYTES {
        return Err("material file exceeds 16 KiB limit".into());
    }
    match path.symlink_metadata() {
        Ok(meta) if !meta.is_file() || is_link(&meta) => {
            return Err("refusing to overwrite non-regular file or symlink".into());
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot inspect target file: {e}")),
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("cannot create library dir: {e}"))?;
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_file_name(format!(".tmp.matlib.{}.{seq}", std::process::id()));
    let mut file = File::create_new(&temp).map_err(|e| format!("stage library file: {e}"))?;
    let write = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let commit = write.and_then(|()| fs::rename(&temp, path));
    if let Err(e) = commit {
        let _ = fs::remove_file(&temp);
        return Err(format!("cannot save library file: {e}"));
    }
    Ok(())
}

fn validate_image_params(node: NodeId, params: &[(String, Value)]) -> Result<(), String> {
    for (key, value) in params {
        match (key.as_str(), value) {
            ("width" | "height", Value::Int(64)) => {}
            ("factor" | "value" | "level", Value::F64(f)) if (0.0..=1.0).contains(f) => {}
            _ => return Err(format!("invalid hero parameter {key} for node {}", node.0)),
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct PreflightSummary {
    expanded_nodes: usize,
    max_depth: usize,
}

fn preflight_nodes_text(
    text: &str,
    expected_header: &str,
    is_subgraph: bool,
    source: &dyn AssetSource,
    depth: usize,
    visiting: &mut BTreeSet<String>,
    memo: &mut BTreeMap<String, PreflightSummary>,
) -> Result<PreflightSummary, String> {
    if text.len() > MAX_BYTES
        || !text.starts_with(expected_header)
        || !text.ends_with('\n')
        || text.contains('\r')
    {
        return Err(if is_subgraph {
            "expected a bounded image subgraph".into()
        } else {
            "expected a bounded image graph".into()
        });
    }
    let mut saw_edges = false;
    let mut local_nodes = 0usize;
    let mut expanded_nodes = 0usize;
    let mut max_child_depth = 0usize;
    for line in text[expected_header.len()..].split_terminator('\n') {
        if line == "edges" {
            saw_edges = true;
            break;
        }
        if line.is_empty() {
            return Err("empty line in material graph nodes section".into());
        }
        local_nodes += 1;
        if local_nodes > MAX_NODES {
            return Err(format!("hero graph limit is {MAX_NODES} nodes"));
        }
        let mut cols = line.splitn(6, ',');
        let (Some(raw_id), Some(type_name), Some(_), Some(_), Some(_), None) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        ) else {
            return Err("malformed node line in material graph".into());
        };
        id(raw_id)?;
        if type_name.starts_with(ASSET_PREFIX) {
            let rel_path = validate_asset_ref(type_name)?;
            let child = preflight_asset(rel_path, source, depth + 1, visiting, memo)?;
            expanded_nodes = expanded_nodes.saturating_add(child.expanded_nodes);
            max_child_depth = max_child_depth.max(child.max_depth);
        } else {
            kind(type_name)?;
            expanded_nodes = expanded_nodes.saturating_add(1);
        }
        if expanded_nodes > MAX_NODES {
            return Err(format!(
                "expanded material graph exceeds {MAX_NODES}-node limit"
            ));
        }
    }
    if !saw_edges {
        return Err("malformed material graph: missing edges section".into());
    }
    if is_subgraph && local_nodes == 0 {
        return Err("linked group must contain at least one node".into());
    }
    Ok(PreflightSummary {
        expanded_nodes,
        max_depth: if is_subgraph {
            1 + max_child_depth
        } else {
            max_child_depth
        },
    })
}

fn preflight_asset(
    rel_path: &str,
    source: &dyn AssetSource,
    depth: usize,
    visiting: &mut BTreeSet<String>,
    memo: &mut BTreeMap<String, PreflightSummary>,
) -> Result<PreflightSummary, String> {
    if visiting.contains(rel_path) {
        return Err(format!("linked group cycle involving {rel_path}"));
    }
    if depth > nodegraph::subgraph::MAX_DEPTH {
        return Err(format!(
            "linked group nesting exceeds depth limit ({}) at {rel_path}",
            nodegraph::subgraph::MAX_DEPTH
        ));
    }
    if let Some(&summary) = memo.get(rel_path) {
        if depth.saturating_sub(1).saturating_add(summary.max_depth)
            > nodegraph::subgraph::MAX_DEPTH
        {
            return Err(format!(
                "linked group nesting exceeds depth limit ({}) at {rel_path}",
                nodegraph::subgraph::MAX_DEPTH
            ));
        }
        return Ok(summary);
    }
    visiting.insert(rel_path.to_owned());
    let result = (|| -> Result<PreflightSummary, String> {
        let text = source
            .read(rel_path)
            .map_err(|e| format!("linked group {rel_path}: {e}"))?;
        preflight_nodes_text(
            &text,
            "schema=1\nkind=subgraph\nnodes\n",
            true,
            source,
            depth,
            visiting,
            memo,
        )
        .map_err(|e| format!("linked group {rel_path}: {e}"))
    })();
    visiting.remove(rel_path);
    if let Ok(summary) = result {
        memo.insert(rel_path.to_owned(), summary);
    }
    result
}

fn preflight_graph_text(text: &str, source: &dyn AssetSource) -> Result<PreflightSummary, String> {
    let mut visiting = BTreeSet::new();
    let mut memo = BTreeMap::new();
    preflight_nodes_text(
        text,
        "schema=1\nkind=graph\nnodes\n",
        false,
        source,
        0,
        &mut visiting,
        &mut memo,
    )
}

fn preflight_asset_root(
    rel_path: &str,
    source: &dyn AssetSource,
) -> Result<PreflightSummary, String> {
    let mut visiting = BTreeSet::new();
    let mut memo = BTreeMap::new();
    preflight_asset(rel_path, source, 1, &mut visiting, &mut memo)
}

fn preflight_graph_with_memo(
    graph: &Graph,
    source: &dyn AssetSource,
    visiting: &mut BTreeSet<String>,
    memo: &mut BTreeMap<String, PreflightSummary>,
) -> Result<PreflightSummary, String> {
    if graph.node_count() > MAX_NODES {
        return Err(format!("hero graph limit is {MAX_NODES} nodes"));
    }
    let mut expanded_nodes = 0usize;
    let mut max_depth = 0usize;
    for (node, n) in graph.nodes() {
        if node.0 >= MAX_NODES as u64 {
            return Err("image node ID exceeds limit".into());
        }
        if n.type_name.starts_with(ASSET_PREFIX) {
            let rel_path = validate_asset_ref(&n.type_name)?;
            let child = preflight_asset(rel_path, source, 1, visiting, memo)?;
            expanded_nodes = expanded_nodes.saturating_add(child.expanded_nodes);
            max_depth = max_depth.max(child.max_depth);
        } else {
            kind(&n.type_name)?;
            expanded_nodes = expanded_nodes.saturating_add(1);
        }
        if expanded_nodes > MAX_NODES {
            return Err(format!(
                "expanded material graph exceeds {MAX_NODES}-node limit"
            ));
        }
    }
    Ok(PreflightSummary {
        expanded_nodes,
        max_depth,
    })
}

fn preflight_graph(graph: &Graph, source: &dyn AssetSource) -> Result<PreflightSummary, String> {
    let mut visiting = BTreeSet::new();
    let mut memo = BTreeMap::new();
    preflight_graph_with_memo(graph, source, &mut visiting, &mut memo)
}

fn validate_graph_and_count(
    graph: &Graph,
    source: &dyn AssetSource,
    visiting: &mut BTreeSet<String>,
    memo: &mut BTreeMap<String, usize>,
) -> Result<usize, String> {
    if graph.node_count() > MAX_NODES {
        return Err(format!("hero graph limit is {MAX_NODES} nodes"));
    }
    let mut total: usize = 0;
    for (node, n) in graph.nodes() {
        if node.0 >= MAX_NODES as u64 {
            return Err("image node ID exceeds limit".into());
        }
        if n.type_name.starts_with(ASSET_PREFIX) {
            let rel_path = validate_asset_ref(&n.type_name)?;
            match n.params.as_slice() {
                [(key, Value::Int(instance))]
                    if key == nodegraph::subgraph::INSTANCE_PARAM
                        && *instance >= 0
                        && *instance < i64::MAX => {}
                _ => {
                    return Err(format!(
                        "invalid linked group instance parameter for node {}",
                        node.0
                    ));
                }
            }
            let sub_count = validate_asset_tree(rel_path, source, visiting, memo)?;
            total = total.saturating_add(sub_count);
        } else {
            kind(&n.type_name)?;
            validate_image_params(node, &n.params)?;
            total = total.saturating_add(1);
        }
        if total > MAX_NODES {
            return Err(format!(
                "expanded material graph exceeds {MAX_NODES}-node limit"
            ));
        }
    }
    Ok(total)
}

fn validate_asset_tree(
    rel_path: &str,
    source: &dyn AssetSource,
    visiting: &mut BTreeSet<String>,
    memo: &mut BTreeMap<String, usize>,
) -> Result<usize, String> {
    if let Some(&count) = memo.get(rel_path) {
        return Ok(count);
    }
    if !visiting.insert(rel_path.to_owned()) {
        return Err(format!("linked group cycle involving {rel_path}"));
    }
    let result = (|| -> Result<usize, String> {
        let text = source
            .read(rel_path)
            .map_err(|e| format!("linked group {rel_path}: {e}"))?;
        if text.len() > MAX_BYTES || !text.starts_with("schema=1\nkind=subgraph\nnodes\n") {
            return Err(format!(
                "linked group {rel_path}: expected a bounded image subgraph"
            ));
        }
        let loaded = nodegraph::subgraph::load_graph(&text, source, &image::register)
            .map_err(|e| format!("linked group {rel_path}: {e}"))?;
        if nodegraph::subgraph::save_asset(&loaded.graph)
            .map_err(|e| format!("linked group {rel_path}: {e}"))?
            != text
        {
            return Err(format!(
                "linked group {rel_path}: expected a canonical nodegraph asset"
            ));
        }
        validate_graph_and_count(&loaded.graph, source, visiting, memo)
    })();
    visiting.remove(rel_path);
    if let Ok(count) = result {
        memo.insert(rel_path.to_owned(), count);
    }
    result
}

fn validate_asset_tree_checked(rel_path: &str, source: &dyn AssetSource) -> Result<usize, String> {
    preflight_asset_root(rel_path, source)?;
    let mut visiting = BTreeSet::new();
    let mut memo = BTreeMap::new();
    validate_asset_tree(rel_path, source, &mut visiting, &mut memo)
}

fn validate_graph_tree(graph: &Graph, source: &dyn AssetSource) -> Result<usize, String> {
    preflight_graph(graph, source)?;
    let mut visiting = BTreeSet::new();
    let mut memo = BTreeMap::new();
    validate_graph_and_count(graph, source, &mut visiting, &mut memo)
}

pub(crate) fn expanded_node_count(graph: &Graph, dir: &Path) -> Result<usize, String> {
    let source = LibraryAssetSource { dir };
    validate_graph_tree(graph, &source)
}

pub(crate) fn open_graph(text: &str) -> Result<GraphDocument, String> {
    if !has_asset_refs(text) {
        return open_standalone_graph(text);
    }
    open_graph_in_dir(text, &active_library_dir())
}

fn open_standalone_graph(text: &str) -> Result<GraphDocument, String> {
    if text.len() > MAX_BYTES
        || !text.starts_with("schema=1\nkind=graph\nnodes\n")
        || text.lines().count() > 4 + 3 * MAX_NODES
    {
        return Err("expected a bounded standalone image graph".into());
    }
    parse_image(text)?;
    GraphDocument::open(text, &NoAssets, &image::register).map_err(|e| format!("graph open: {e}"))
}

/// Opens a bounded image graph document, resolving any linked `.bsg` assets
/// strictly from `dir` without reading or mutating `ACTIVE_LIBRARY_DIR`.
pub fn open_graph_in_dir(text: &str, dir: &Path) -> Result<GraphDocument, String> {
    open_graph_from_source(text, &LibrarySnapshot::new(dir, None))
}

/// The linked group files that reading `text` from `dir` opens, nested ones
/// included. A group reads nothing but other groups.
pub(crate) fn linked_group_files(text: &str, dir: &Path) -> Result<Vec<String>, String> {
    let snapshot = LibrarySnapshot::new(dir, None);
    open_graph_from_source(text, &snapshot)?;
    Ok(snapshot.into_versions().into_keys().collect())
}

fn open_graph_from_source(text: &str, source: &dyn AssetSource) -> Result<GraphDocument, String> {
    if text.len() > MAX_BYTES
        || !text.starts_with("schema=1\nkind=graph\nnodes\n")
        || text.lines().count() > 4 + 3 * MAX_NODES
    {
        return Err("expected a bounded image graph".into());
    }
    if !has_asset_refs(text) {
        return open_standalone_graph(text);
    }
    preflight_graph_text(text, source)?;
    let doc = GraphDocument::open(text, source, &image::register)
        .map_err(|e| format!("graph open: {e}"))?;
    validate_graph_tree(doc.graph(), source)?;
    Ok(doc)
}

pub(super) fn parse_image(text: &str) -> Result<Graph, String> {
    // Parse against plain image kinds without touching the filesystem.
    let mut registry = KindRegistry::new();
    image::register(&mut registry).map_err(|e| format!("image registry: {e:?}"))?;
    let parsed = nodegraph::format::parse(text, &registry)
        .map_err(|e| format!("invalid image graph: {e:?}"))?;
    if parsed.node_count() > MAX_NODES {
        return Err(format!("hero graph limit is {MAX_NODES} nodes"));
    }
    for (node, n) in parsed.nodes() {
        kind(&n.type_name)?;
        if node.0 >= MAX_NODES as u64 {
            return Err("image node ID exceeds limit".into());
        }
        validate_image_params(node, &n.params)?;
    }
    Ok(parsed)
}

pub(crate) fn save_named_group(
    doc: &GraphDocument,
    selection: &[NodeId],
    name: &str,
    dir: &Path,
) -> Result<(), String> {
    validate_library_name(name)?;
    if selection.is_empty() {
        return Err("select at least one node for the group".into());
    }
    let text = doc.group_asset(selection).map_err(|e| e.to_string())?;
    if text.len() > MAX_BYTES {
        return Err("group exceeds 16 KiB limit".into());
    }
    let asset_path = format!("{name}.bsg");
    let base = LibraryAssetSource { dir };
    let overlay = OverlayAssetSource {
        override_path: &asset_path,
        override_text: &text,
        base: &base,
    };
    preflight_asset_root(&asset_path, &overlay)?;
    let mut probe_registry = KindRegistry::new();
    nodegraph::subgraph::load_asset(&asset_path, &overlay, &image::register, &mut probe_registry)
        .map_err(|e| format!("invalid group '{name}': {e}"))?;
    validate_asset_tree_checked(&asset_path, &overlay)?;
    write_regular_atomic(&dir.join(&asset_path), &text)
}

pub(crate) fn insert_linked_group(
    doc: &mut GraphDocument,
    name: &str,
    dir: &Path,
    position: Position,
    versions: &mut GroupVersions,
) -> Result<NodeId, String> {
    validate_library_name(name)?;
    if !position.x.is_finite() || !position.y.is_finite() {
        return Err("invalid node position".into());
    }
    if doc.graph().node_count() >= MAX_NODES {
        return Err(format!("hero graph limit is {MAX_NODES} nodes"));
    }
    let asset_path = format!("{name}.bsg");
    let source = LibrarySnapshot::new(dir, Some(versions));
    let mut preflight_visiting = BTreeSet::new();
    let mut preflight_memo = BTreeMap::new();
    let asset_preflight = preflight_asset(
        &asset_path,
        &source,
        1,
        &mut preflight_visiting,
        &mut preflight_memo,
    )?;
    let current_preflight = preflight_graph_with_memo(
        doc.graph(),
        &source,
        &mut preflight_visiting,
        &mut preflight_memo,
    )?;
    if current_preflight
        .expanded_nodes
        .saturating_add(asset_preflight.expanded_nodes)
        > MAX_NODES
    {
        return Err(format!(
            "inserting group '{name}' ({} nodes) would exceed the {MAX_NODES}-node limit",
            asset_preflight.expanded_nodes
        ));
    }
    let mut probe_registry = KindRegistry::new();
    nodegraph::subgraph::load_asset(&asset_path, &source, &image::register, &mut probe_registry)
        .map_err(|e| format!("invalid linked group '{name}': {e}"))?;
    let mut visiting = BTreeSet::new();
    let mut memo = BTreeMap::new();
    let asset_expanded = validate_asset_tree(&asset_path, &source, &mut visiting, &mut memo)?;
    let current_expanded =
        validate_graph_and_count(doc.graph(), &source, &mut visiting, &mut memo)?;
    if current_expanded.saturating_add(asset_expanded) > MAX_NODES {
        return Err(format!(
            "inserting group '{name}' ({asset_expanded} nodes) would exceed the {MAX_NODES}-node limit"
        ));
    }
    let current_text = doc.write().map_err(|e| e.to_string())?;
    if current_text.len() + asset_path.len() + 48 > MAX_BYTES {
        return Err("graph would exceed 16 KiB limit".into());
    }
    match doc.register_asset(&asset_path, &source, &image::register) {
        Ok(()) => {}
        Err(SubgraphError::Kind(nodegraph::kind::NodeError::DuplicateType(_))) => {}
        Err(e) => return Err(format!("cannot register linked group '{name}': {e}")),
    }
    let added = doc
        .edit(|e| {
            let added = e.add_instance(&asset_path, position)?;
            if added.0 >= MAX_NODES as u64 {
                return Err(nodegraph::graph::GraphError::IdsExhausted.into());
            }
            Ok(added)
        })
        .map_err(|e| e.to_string())?;
    let resolved = source.into_versions();
    // Undo can restore registrations that no longer have a visible node.
    versions.extend(resolved);
    Ok(added)
}

pub(crate) fn load_named_group_as_draft(
    name: &str,
    dir: &Path,
) -> Result<(GraphDocument, GroupVersions), String> {
    validate_library_name(name)?;
    let asset_path = format!("{name}.bsg");
    let source = LibrarySnapshot::new(dir, None);
    let text = source
        .read(&asset_path)
        .map_err(|e| format!("cannot load group '{name}': {e}"))?;
    preflight_asset_root(&asset_path, &source)?;
    let mut probe_registry = KindRegistry::new();
    nodegraph::subgraph::load_asset(&asset_path, &source, &image::register, &mut probe_registry)
        .map_err(|e| format!("invalid group '{name}': {e}"))?;
    validate_asset_tree_checked(&asset_path, &source)?;
    let (body, _) = text
        .split_once("\nexports\n")
        .ok_or_else(|| format!("group '{name}' is missing exports section"))?;
    let body = body
        .strip_prefix("schema=1\nkind=subgraph\n")
        .ok_or_else(|| format!("group '{name}' has invalid header"))?;
    let graph_text = format!("schema=1\nkind=graph\n{body}\n");
    let draft = open_graph_from_source(&graph_text, &source)?;
    let mut versions = source.into_versions();
    // The opened group itself was expanded into editable nodes.
    versions.remove(&asset_path);
    Ok((draft, versions))
}

fn list_library_entries(
    dir: &Path,
    ext: &str,
    exclude_legacy_slots: bool,
) -> Result<Vec<String>, String> {
    match dir.symlink_metadata() {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
        Ok(_) => return Err("library path is not a directory".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot read library directory: {e}")),
    }
    let mut names = Vec::new();
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot list library directory: {e}"))?;
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && !is_link(&m))
        {
            continue;
        }
        let Some(file_name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(stem) = file_name.strip_suffix(ext) else {
            continue;
        };
        if validate_library_name(stem).is_err() {
            continue;
        }
        if exclude_legacy_slots && is_legacy_slot_name(stem) {
            continue;
        }
        names.push(stem.to_owned());
    }
    names.sort();
    names.dedup();
    Ok(names)
}

pub(crate) fn list_named_groups(dir: &Path) -> Result<Vec<String>, String> {
    list_library_entries(dir, ".bsg", false)
}

pub(crate) fn save_named_graph(doc: &GraphDocument, name: &str, dir: &Path) -> Result<(), String> {
    validate_graph_name(name)?;
    let text = doc.write().map_err(|e| e.to_string())?;
    open_graph_in_dir(&text, dir)?;
    write_regular_atomic(&dir.join(format!("{name}.bsgraph")), &text)
}

pub(crate) fn load_named_graph_as_draft(
    name: &str,
    dir: &Path,
) -> Result<(GraphDocument, GroupVersions), String> {
    validate_graph_name(name)?;
    let text = read_regular_bounded(
        &dir.join(format!("{name}.bsgraph")),
        &format!("graph '{name}'"),
    )?;
    let source = LibrarySnapshot::new(dir, None);
    let draft = open_graph_from_source(&text, &source)?;
    Ok((draft, source.into_versions()))
}

pub(crate) fn list_named_graphs(dir: &Path) -> Result<Vec<String>, String> {
    list_library_entries(dir, ".bsgraph", true)
}

fn validate_roles(graph: &Graph, output: NodeId, solid: NodeId) -> Result<(), String> {
    if !graph
        .node(output)
        .is_some_and(|n| n.type_name == "image.blend")
        || !graph
            .node(solid)
            .is_some_and(|n| n.type_name == "image.solid")
    {
        return Err("graph_assign needs an output blend and a solid source".into());
    }
    let mut visited = BTreeSet::new();
    let mut pending = vec![output];
    while let Some(node) = pending.pop() {
        if visited.insert(node) {
            for input in &graph.node(node).ok_or("missing graph node")?.inputs {
                let wire = graph
                    .source_of(node, &input.name)
                    .ok_or_else(|| format!("unconnected input {}.{}", node.0, input.name))?;
                pending.push(wire.from);
            }
        }
    }
    if visited.len() != graph.node_count() {
        return Err("every node must feed the assigned blend".into());
    }
    Ok(())
}

impl ProceduralTextureGraph {
    /// Opens a bounded image graph document using an explicit library directory,
    /// without reading or mutating `ACTIVE_LIBRARY_DIR`.
    pub fn open_graph_in_dir(text: &str, dir: &Path) -> Result<GraphDocument, String> {
        open_graph_in_dir(text, dir)
    }

    /// Opens and validates an authored procedural texture graph using an explicit
    /// library directory, without reading or mutating `ACTIVE_LIBRARY_DIR`.
    pub fn authored_in_dir(
        text: &str,
        blend_node: NodeId,
        solid_node: NodeId,
        dir: &Path,
    ) -> Result<Self, String> {
        Self::authored_from_source(
            text,
            blend_node,
            solid_node,
            &LibrarySnapshot::new(dir, None),
        )
    }

    fn authored_from_source(
        text: &str,
        blend_node: NodeId,
        solid_node: NodeId,
        source: &dyn AssetSource,
    ) -> Result<Self, String> {
        let document = open_graph_from_source(text, source)?;
        validate_roles(document.graph(), blend_node, solid_node)?;
        Ok(Self {
            document,
            blend_node,
            solid_node,
            authored: true,
            applied_tint: None,
        })
    }
}

fn add(
    doc: &mut GraphDocument,
    dir: &Path,
    name: &str,
    x: &str,
    y: &str,
    params: &[&str],
) -> Result<NodeId, String> {
    kind(name)?;
    if doc.graph().node_count() >= MAX_NODES {
        return Err("hero graph limit is 64 nodes".into());
    }
    if expanded_node_count(doc.graph(), dir)? >= MAX_NODES {
        return Err("expanded material graph limit is 64 nodes".into());
    }
    let position = Position {
        x: coord(x)?,
        y: coord(y)?,
    };
    let args = match (name, params) {
        ("image.gradient", []) => vec![Value::Int(64), Value::Int(64)],
        ("image.solid", [v]) => vec![Value::Int(64), Value::Int(64), scalar(v)?],
        ("image.blend" | "image.threshold", [v]) => vec![scalar(v)?],
        ("image.blur" | "image.invert" | "image.add" | "image.multiply", []) => vec![],
        _ => return Err(format!("wrong parameter count for {name}")),
    };
    doc.edit(|e| {
        let added = e.add_node(name, args, position)?;
        if added.0 >= MAX_NODES as u64 {
            return Err(nodegraph::graph::GraphError::IdsExhausted.into());
        }
        Ok(added)
    })
    .map_err(|e| e.to_string())
}

fn resolve_output_port(
    graph: &Graph,
    from: NodeId,
    explicit: Option<&str>,
) -> Result<String, String> {
    let node = graph
        .node(from)
        .ok_or_else(|| format!("unknown graph node {}", from.0))?;
    if let Some(port) = explicit {
        if node.outputs.iter().any(|p| p.name == port) {
            return Ok(port.to_owned());
        }
        return Err(format!("unknown output port {}.{}", from.0, port));
    }
    if node.outputs.iter().any(|p| p.name == "out") {
        return Ok("out".to_owned());
    }
    if node.outputs.len() == 1 {
        return Ok(node.outputs[0].name.clone());
    }
    Err(format!(
        "specify output port for node {} ({} outputs)",
        from.0,
        node.outputs.len()
    ))
}

impl DesktopStudioApp {
    pub fn set_material_library_dir(&mut self, dir: &Path) {
        if let Err(error) = self.change_material_library(dir) {
            self.mode_status = format!("Cannot change material library: {error}");
        }
    }

    fn change_material_library(&mut self, dir: &Path) -> Result<(), String> {
        let dir = &if self.material_library_dir() == dir {
            dir.to_owned()
        } else {
            self.named_path(dir)
        };
        self.check_material_library_at(dir)?;
        if self.material_library_dir() != *dir {
            self.clear_graph_scan();
        }
        self.material_panel.set_folder(dir.to_path_buf());
        set_active_library_dir(Some(dir.to_path_buf()));
        Ok(())
    }

    fn clear_graph_scan(&mut self) {
        if let Some(baseline) = &mut self.linked_baseline {
            baseline.scan = None;
        }
    }

    fn active_group_versions(&self) -> Option<&GroupVersions> {
        self.linked_baseline.as_ref().map(|b| {
            if self.graph_draft.is_some() {
                &b.draft
            } else {
                &b.live
            }
        })
    }

    fn graph_revision(&self, dir: &Path) -> Result<ScanRevision, String> {
        let doc = self
            .graph_draft
            .as_ref()
            .unwrap_or(&self.proc_graph.document);
        Ok(ScanRevision {
            project: self.project_path(),
            library: dir.to_owned(),
            generation: self.material_generation,
            draft: self.graph_draft.is_some(),
            version: doc.graph().version(),
            text: doc.write().map_err(|e| e.to_string())?,
        })
    }

    /// Stage both sets of dependencies before the project load commits. A
    /// settings-only import keeps the current material and its asset versions.
    pub(crate) fn prepare_graph_baseline(
        &self,
        restored: Option<&ProceduralTextureGraph>,
        draft: Option<&GraphDocument>,
        dir: &Path,
    ) -> Result<Option<LinkedBaseline>, String> {
        let live = restored.unwrap_or(&self.proc_graph);
        let mut baseline = LinkedBaseline::default();
        if live.authored {
            let known = if restored.is_none() {
                self.linked_baseline.as_ref().map(|b| &b.live)
            } else {
                None
            };
            let source = LibrarySnapshot::new(dir, known);
            preflight_graph(live.document.graph(), &source)?;
            baseline.live = source.into_versions();
        }
        if let Some(draft) = draft {
            let source = LibrarySnapshot::new(dir, None);
            preflight_graph(draft.graph(), &source)?;
            baseline.draft = source.into_versions();
        }
        Ok((!baseline.live.is_empty() || !baseline.draft.is_empty()).then_some(baseline))
    }

    /// An untitled app may inherit the thread's current library. Once a group
    /// is resolved, another app changing that default must not redirect it.
    pub(crate) fn bind_graph_library(&mut self, dir: &Path) {
        if self.material_panel.folder().is_none() {
            self.material_panel.set_folder(dir.to_owned());
        }
    }

    pub(crate) fn adopt_material_draft(
        &mut self,
        (draft, versions): (GraphDocument, GroupVersions),
    ) {
        if !versions.is_empty() {
            self.bind_graph_library(&self.material_library_dir());
        }
        let baseline = self.linked_baseline.get_or_insert_default();
        baseline.draft = versions;
        baseline.scan = None;
        self.graph_draft = Some(draft);
    }

    pub(crate) fn copy_material_draft(&mut self) -> Result<(), String> {
        let dir = self.material_library_dir();
        let text = self
            .proc_graph
            .document
            .write()
            .map_err(|e| e.to_string())?;
        let source = LibrarySnapshot::new(&dir, self.active_group_versions());
        let draft = open_graph_from_source(&text, &source)?;
        let versions = source.into_versions();
        self.adopt_material_draft((draft, versions));
        Ok(())
    }

    pub(crate) fn check_active_groups(&self, dir: &Path) -> Result<(), String> {
        let doc = self
            .graph_draft
            .as_ref()
            .unwrap_or(&self.proc_graph.document);
        let source = LibrarySnapshot::new(dir, self.active_group_versions());
        preflight_graph(doc.graph(), &source)?;
        Ok(())
    }

    pub fn material_library_dir(&self) -> PathBuf {
        self.material_panel
            .folder()
            .map(Path::to_path_buf)
            .unwrap_or_else(active_library_dir)
    }

    fn project_material_graphs(&self) -> impl Iterator<Item = &GraphDocument> {
        self.proc_graph
            .authored
            .then_some(&self.proc_graph.document)
            .into_iter()
            .chain(self.graph_draft.as_ref())
    }

    pub(crate) fn needs_material_library(&self) -> bool {
        self.project_material_graphs().any(|doc| {
            doc.graph()
                .nodes()
                .any(|(_, node)| node.type_name.starts_with(ASSET_PREFIX))
        })
    }

    /// Destination parsing alone cannot identify a changed draft dependency or
    /// a different graph that happens to produce the same material pixels.
    /// Reuse the bounded recursive traversal, including nested group references.
    pub(crate) fn check_material_library_at(&self, destination: &Path) -> Result<(), String> {
        let current = self.material_library_dir();
        let target = LibraryAssetSource { dir: destination };
        let baseline = self.linked_baseline.as_ref();
        let live = self
            .proc_graph
            .authored
            .then_some(&self.proc_graph.document);
        for (doc, known) in [
            (live, baseline.map(|b| &b.live)),
            (self.graph_draft.as_ref(), baseline.map(|b| &b.draft)),
        ] {
            let Some(doc) = doc else { continue };
            let source = LibrarySnapshot::new(&current, known);
            preflight_graph(doc.graph(), &source)?;
            if current == destination {
                continue;
            }
            for (path, text) in source.texts.into_inner() {
                let other = target.read(&path).map_err(|e| {
                    format!("linked group {}: {e}", destination.join(&path).display())
                })?;
                if other != text {
                    return Err(format!(
                        "Linked group {path} differs in {}. Choose a folder with the same library.",
                        destination.display()
                    ));
                }
            }
        }
        Ok(())
    }

    fn sync_library_dir(&self) -> PathBuf {
        let dir = self.material_library_dir();
        set_active_library_dir(Some(dir.clone()));
        dir
    }

    pub fn list_material_groups(&self) -> Result<Vec<String>, String> {
        let dir = self.sync_library_dir();
        list_named_groups(&dir)
    }

    pub fn list_material_graphs(&self) -> Result<Vec<String>, String> {
        let dir = self.sync_library_dir();
        list_named_graphs(&dir)
    }

    pub fn save_material_group(&self, name: &str, nodes: &[NodeId]) -> Result<(), String> {
        let dir = self.sync_library_dir();
        let doc = self
            .graph_draft
            .as_ref()
            .unwrap_or(&self.proc_graph.document);
        let all_nodes: Vec<NodeId>;
        let selection = if nodes.is_empty() {
            all_nodes = doc.graph().nodes().map(|(id, _)| id).collect();
            &all_nodes
        } else {
            nodes
        };
        self.check_active_groups(&dir)?;
        save_named_group(doc, selection, name, &dir)
    }

    pub fn load_material_group_draft(&mut self, name: &str) -> Result<(), String> {
        if self.graph_draft.is_some() {
            return Err("assign or abort the existing draft".into());
        }
        let dir = self.sync_library_dir();
        let draft = load_named_group_as_draft(name, &dir)?;
        self.adopt_material_draft(draft);
        Ok(())
    }

    pub fn insert_linked_material_group(
        &mut self,
        name: &str,
        pos: Option<Position>,
    ) -> Result<NodeId, String> {
        let dir = self.sync_library_dir();
        let draft = self
            .graph_draft
            .as_mut()
            .ok_or("start a draft before inserting a group")?;
        let position = match pos {
            Some(p) => p,
            None => next_free_position(draft.graph())?,
        };
        let versions = &mut self.linked_baseline.get_or_insert_default().draft;
        let node = insert_linked_group(draft, name, &dir, position, versions)?;
        self.bind_graph_library(&dir);
        Ok(node)
    }

    pub fn reload_linked_material_groups(&mut self) -> Result<(), String> {
        let dir = self.sync_library_dir();
        if let Some(draft) = self.graph_draft.as_ref() {
            let source = draft.write().map_err(|e| e.to_string())?;
            let snapshot = LibrarySnapshot::new(&dir, None);
            let reloaded = open_graph_from_source(&source, &snapshot)?;
            self.adopt_material_draft((reloaded, snapshot.into_versions()));
            return Ok(());
        }
        if !self.proc_graph.authored {
            return Ok(());
        }
        self.check_graph_edit()?;
        let source = self.proc_graph.source()?;
        let blend_node = self.proc_graph.blend_node;
        let solid_node = self.proc_graph.solid_node;
        let applied_tint = self.proc_graph.applied_tint;
        let snapshot = LibrarySnapshot::new(&dir, None);
        let mut reloaded = ProceduralTextureGraph::authored_from_source(
            &source, blend_node, solid_node, &snapshot,
        )?;
        reloaded.applied_tint = applied_tint;
        if let Some(tint) = applied_tint {
            reloaded.evaluate_rgba(tint)?;
        }
        let prior = std::mem::replace(&mut self.proc_graph, reloaded);
        if let Err(error) = self.refresh_canvas_from_proc_graph("graph_reload") {
            self.proc_graph = prior;
            return Err(error);
        }
        self.linked_baseline = Some(LinkedBaseline {
            live: snapshot.into_versions(),
            ..Default::default()
        });
        Ok(())
    }

    pub fn save_material_graph(&self, name: &str) -> Result<(), String> {
        let dir = self.sync_library_dir();
        let doc = self
            .graph_draft
            .as_ref()
            .unwrap_or(&self.proc_graph.document);
        self.check_active_groups(&dir)?;
        save_named_graph(doc, name, &dir)
    }

    pub fn load_material_graph_draft(&mut self, name: &str) -> Result<(), String> {
        if self.graph_draft.is_some() {
            return Err("assign or abort the existing draft".into());
        }
        let dir = self.sync_library_dir();
        let draft = load_named_graph_as_draft(name, &dir)?;
        self.adopt_material_draft(draft);
        Ok(())
    }

    pub(super) fn assign_material(&mut self, output: NodeId, solid: NodeId) -> Result<(), String> {
        let dir = self.sync_library_dir();
        let draft = self
            .graph_draft
            .as_ref()
            .ok_or("graph_new required before graph_assign")?;
        let source = draft.write().map_err(|e| e.to_string())?;
        // Assignment starts a new undo boundary. Replaying draft commands
        // backwards must never expose a half-wired graph to the live renderer.
        let snapshot = LibrarySnapshot::new(&dir, self.active_group_versions());
        let mut next =
            ProceduralTextureGraph::authored_from_source(&source, output, solid, &snapshot)?;
        let versions = snapshot.into_versions();
        let paint = &mut self.workspace.interactive.paint;
        let db = &mut self.workspace.context.doc.db;
        paint.check_source(db)?;
        let base = next.base_pixels(Some(paint.brush_color))?;
        if !self.proc_graph.authored {
            let prior = self.proc_graph.base_pixels(self.proc_graph.applied_tint)?;
            paint.start_layer();
            if paint.pixels != prior {
                let painted = std::mem::replace(&mut paint.pixels, prior);
                paint.snapshot();
                for (i, pixel) in painted.iter().enumerate() {
                    if paint.pixels[i] != *pixel {
                        paint.mark_override(i);
                    }
                }
                paint.pixels = painted;
            }
        }
        paint.rebase_paint(&base);
        paint.commit_to_asset_db(db)?;
        self.proc_graph = next;
        self.graph_draft = None;
        self.linked_baseline = Some(LinkedBaseline {
            live: versions,
            ..Default::default()
        });
        self.workspace.context.selected_uri = Some(SOURCE.into());
        self.show_authored_hero();
        Ok(())
    }

    pub(crate) fn show_authored_hero(&mut self) {
        let result = self
            .workspace
            .interactive
            .paint
            .bind_dcc_preview(&mut self.workspace.context.doc.db)
            .and_then(|()| self.load_hero_mesh_to_visbuffer().map(|_| ()));
        if let Err(e) = result {
            self.mode_status = format!("Graph committed, DCC preview stale: {e}");
        }
    }

    pub(crate) fn check_graph_edit(&self) -> Result<(), String> {
        if self.graph_draft.is_some() {
            return Err("assign or abort the graph draft first".into());
        }
        if self.proc_graph.authored {
            self.workspace
                .interactive
                .paint
                .check_source(&self.workspace.context.doc.db)?;
        }
        Ok(())
    }

    pub(crate) fn graph_script(&mut self, tokens: &[&str]) -> Result<Option<String>, String> {
        match tokens {
            ["graph_library_dir", dir] => {
                self.change_material_library(Path::new(dir))?;
            }
            ["graph_new", "kind=math"] => {
                return self.math_graph_script(&["math_graph_new"]);
            }
            ["graph_abort", "kind=math"] => {
                self.math_graph.take().ok_or("no math graph open")?;
            }
            ["graph_kinds"] => {
                let rows: Vec<String> = registry_listing()
                    .into_iter()
                    .map(|entry| match entry.message {
                        None => format!("{}:{}", entry.kind.name(), entry.node_types.len()),
                        Some(_) => format!("{}:unsupported", entry.kind.name()),
                    })
                    .collect();
                return Ok(Some(rows.join(";")));
            }
            ["graph_linked_scan"] => {
                let dir = self.sync_library_dir();
                let doc = self
                    .graph_draft
                    .as_ref()
                    .unwrap_or(&self.proc_graph.document);
                let revision = self.graph_revision(&dir)?;
                let source = LibrarySnapshot::new(&dir, self.active_group_versions());
                preflight_graph(doc.graph(), &source)?;
                let index =
                    LinkedInstanceIndex::scan(doc.graph(), &source).map_err(|e| e.to_string())?;
                let reply = format!(
                    "instances={};assets={}",
                    index.instance_count(),
                    index.asset_count()
                );
                self.linked_baseline.get_or_insert_default().scan =
                    Some(LinkedScan { revision, index });
                return Ok(Some(reply));
            }
            ["graph_linked_stale"] => {
                let dir = self.sync_library_dir();
                let baseline = self
                    .linked_baseline
                    .as_ref()
                    .and_then(|baseline| baseline.scan.as_ref())
                    .ok_or("graph_linked_scan required first")?;
                if baseline.revision != self.graph_revision(&dir)? {
                    return Err("graph or project changed. Run graph_linked_scan again".into());
                }
                let doc = self
                    .graph_draft
                    .as_ref()
                    .unwrap_or(&self.proc_graph.document);
                let source = LibrarySnapshot::new(&dir, None);
                preflight_graph(doc.graph(), &source)?;
                let report = baseline
                    .index
                    .detect_staleness(&source)
                    .map_err(|e| e.to_string())?;
                if !report.is_stale() {
                    return Ok(Some("stale=none".into()));
                }
                let nodes: Vec<String> = report
                    .stale_node_ids()
                    .iter()
                    .map(|n| n.0.to_string())
                    .collect();
                return Ok(Some(format!(
                    "stale={};nodes={}",
                    report.stale_asset_paths().join(" "),
                    nodes.join(" ")
                )));
            }
            ["graph_group_unlink", node] => {
                let created = self.graph_group_unlink(id(node)?)?;
                let ids: Vec<String> = created.iter().map(|n| n.0.to_string()).collect();
                return Ok(Some(ids.join(" ")));
            }
            ["graph_slot_save_linked", n, raw_ids @ ..] => {
                let ids: Vec<NodeId> = raw_ids.iter().map(|s| id(s)).collect::<Result<_, _>>()?;
                return self.save_linked_material_slot(slot(n)?, &ids).map(Some);
            }
            ["graph_slot_insert_linked", n] => {
                return self
                    .insert_linked_material_slot(slot(n)?, None)
                    .map(|node| Some(node.0.to_string()));
            }
            ["graph_slot_insert_linked", n, x, y] => {
                let pos = Position {
                    x: coord(x)?,
                    y: coord(y)?,
                };
                return self
                    .insert_linked_material_slot(slot(n)?, Some(pos))
                    .map(|node| Some(node.0.to_string()));
            }
            ["graph_new"] => {
                if self.graph_draft.is_some() {
                    return Err("assign or abort the existing draft".into());
                }
                self.adopt_material_draft((open_standalone_graph(EMPTY)?, GroupVersions::new()));
            }
            ["graph_abort"] => {
                self.graph_draft.take().ok_or("no graph draft")?;
                if let Some(baseline) = &mut self.linked_baseline {
                    baseline.scan = None;
                    baseline.draft.clear();
                }
            }
            ["graph_assign", out, solid] => self.assign_material(id(out)?, id(solid)?)?,
            ["graph_reload"] => self.reload_linked_material_groups()?,
            ["graph_group_list"] => {
                return self
                    .list_material_groups()
                    .map(|list| Some(list.join("\n")));
            }
            ["graph_list"] => {
                return self
                    .list_material_graphs()
                    .map(|list| Some(list.join("\n")));
            }
            ["graph_group_load", name] => {
                self.load_material_group_draft(name)?;
                return Ok(Some((*name).to_string()));
            }
            ["graph_load", name] => {
                self.load_material_graph_draft(name)?;
                return Ok(Some((*name).to_string()));
            }
            ["graph_group_save", name, raw_ids @ ..] => {
                let ids: Vec<NodeId> = raw_ids.iter().map(|s| id(s)).collect::<Result<_, _>>()?;
                self.save_material_group(name, &ids)?;
                return Ok(Some((*name).to_string()));
            }
            ["graph_save", name] => {
                self.save_material_graph(name)?;
                return Ok(Some((*name).to_string()));
            }
            ["graph_group_insert", name] => {
                return self
                    .insert_linked_material_group(name, None)
                    .map(|node| Some(node.0.to_string()));
            }
            ["graph_group_insert", name, x, y] => {
                let pos = Position {
                    x: coord(x)?,
                    y: coord(y)?,
                };
                return self
                    .insert_linked_material_group(name, Some(pos))
                    .map(|node| Some(node.0.to_string()));
            }
            ["graph_ports", node] => {
                let doc = self
                    .graph_draft
                    .as_ref()
                    .unwrap_or(&self.proc_graph.document);
                let node_id = id(node)?;
                let entry = doc
                    .graph()
                    .node(node_id)
                    .ok_or_else(|| format!("unknown graph node {}", node_id.0))?;
                let inputs: Vec<&str> = entry.inputs.iter().map(|p| p.name.as_str()).collect();
                let outputs: Vec<&str> = entry.outputs.iter().map(|p| p.name.as_str()).collect();
                return Ok(Some(format!(
                    "in={};out={}",
                    inputs.join(","),
                    outputs.join(",")
                )));
            }
            ["query", "graph"] => {
                let doc = self
                    .graph_draft
                    .as_ref()
                    .unwrap_or(&self.proc_graph.document);
                return doc.write().map(Some).map_err(|e| e.to_string());
            }
            ["graph_undo"] | ["graph_redo"] => {
                let undo = tokens[0] == "graph_undo";
                let moved = if let Some(doc) = self.graph_draft.as_mut() {
                    if undo { doc.undo() } else { doc.redo() }.map_err(|e| e.to_string())?
                } else if undo {
                    self.undo_procedural_nodegraph()?
                } else {
                    self.redo_procedural_nodegraph()?
                };
                if !moved {
                    return Err("graph history is empty".into());
                }
            }
            _ => {
                let dir = self.sync_library_dir();
                let live = self.graph_draft.is_none();
                if live {
                    if !self.proc_graph.authored {
                        return Err("graph_new required to author a graph".into());
                    }
                    self.check_graph_edit()?;
                }
                let doc = self
                    .graph_draft
                    .as_mut()
                    .unwrap_or(&mut self.proc_graph.document);
                match tokens {
                    ["graph_add", name, x, y, params @ ..] if !live => {
                        return add(doc, &dir, name, x, y, params)
                            .map(|node| Some(node.0.to_string()));
                    }
                    ["graph_remove", node] if !live => {
                        let node = id(node)?;
                        doc.edit(|e| e.remove_node(node))
                            .map_err(|e| e.to_string())?;
                    }
                    ["graph_disconnect", to, port] if !live => {
                        let to = id(to)?;
                        doc.edit(|e| e.disconnect(to, port))
                            .map_err(|e| e.to_string())?;
                    }
                    ["graph_connect" | "graph_rewire", from, to, port] => {
                        let (from, to) = (id(from)?, id(to)?);
                        let from_port = resolve_output_port(doc.graph(), from, None)?;
                        let replace = tokens[0] == "graph_rewire";
                        if live {
                            let mut candidate = doc.graph().clone();
                            if replace {
                                candidate.disconnect(to, port).map_err(|e| e.to_string())?;
                            }
                            candidate
                                .connect(from, &from_port, to, port)
                                .map_err(|e| e.to_string())?;
                            validate_roles(
                                &candidate,
                                self.proc_graph.blend_node,
                                self.proc_graph.solid_node,
                            )?;
                        }
                        doc.edit(|e| {
                            if replace {
                                e.disconnect(to, port)?;
                            }
                            e.connect(from, &from_port, to, port)
                        })
                        .map_err(|e| e.to_string())?;
                    }
                    [
                        "graph_connect" | "graph_rewire",
                        from,
                        from_port,
                        to,
                        to_port,
                    ] => {
                        let (from, to) = (id(from)?, id(to)?);
                        let from_port = resolve_output_port(doc.graph(), from, Some(from_port))?;
                        let replace = tokens[0] == "graph_rewire";
                        if live {
                            let mut candidate = doc.graph().clone();
                            if replace {
                                candidate
                                    .disconnect(to, to_port)
                                    .map_err(|e| e.to_string())?;
                            }
                            candidate
                                .connect(from, &from_port, to, to_port)
                                .map_err(|e| e.to_string())?;
                            validate_roles(
                                &candidate,
                                self.proc_graph.blend_node,
                                self.proc_graph.solid_node,
                            )?;
                        }
                        doc.edit(|e| {
                            if replace {
                                e.disconnect(to, to_port)?;
                            }
                            e.connect(from, &from_port, to, to_port)
                        })
                        .map_err(|e| e.to_string())?;
                    }
                    ["graph_set", node, key @ ("value" | "factor" | "level"), v] => {
                        doc.set_param(id(node)?, key, scalar(v)?)
                            .map_err(|e| e.to_string())?;
                    }
                    _ => {
                        return Err(format!(
                            "unsupported graph command or arguments: {}",
                            tokens[0]
                        ));
                    }
                }
                if live {
                    self.refresh_canvas_from_proc_graph(tokens[0])?;
                }
            }
        }
        Ok(None)
    }
}

impl DesktopStudioApp {
    /// `math_graph_*` verbs: a scalar `math.*` graph beside the image material graph.
    /// The image draft and live material are never touched.
    pub(crate) fn math_graph_script(&mut self, tokens: &[&str]) -> Result<Option<String>, String> {
        let err = |e: crate::graph_kinds_host::GraphKindsError| e.to_string();
        let num = |s: &str| -> Result<f64, String> {
            s.parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("invalid number {s}"))
        };
        match tokens {
            ["math_graph_new"] => {
                self.check_math_replacement()?;
                self.math_graph = Some(MathGraph::new().map_err(err)?);
                return Ok(None);
            }
            ["math_graph_open"] => {
                self.check_math_replacement()?;
                let text = self
                    .project_doc(MATH_GRAPH_DOC)
                    .ok_or("the project has no saved math graph")?;
                self.math_graph = Some(MathGraph::open(&text).map_err(err)?);
                return Ok(None);
            }
            ["math_graph_close"] => {
                self.check_math_replacement()?;
                self.math_graph.take().ok_or("no math graph open")?;
                return Ok(None);
            }
            _ => {}
        }
        let graph = self
            .math_graph
            .as_mut()
            .ok_or("math_graph_new or graph_new kind=math required")?;
        match tokens {
            ["math_graph_add", kind, params @ ..] => {
                let params: Vec<f64> = params.iter().map(|p| num(p)).collect::<Result<_, _>>()?;
                let node = graph.add_node(kind, &params).map_err(err)?;
                Ok(Some(node.0.to_string()))
            }
            ["math_graph_connect", from, to, port] => {
                graph.connect(id(from)?, id(to)?, port).map_err(err)?;
                Ok(None)
            }
            ["math_graph_set", node, param, value] => {
                graph
                    .set_param(id(node)?, param, num(value)?)
                    .map_err(err)?;
                Ok(None)
            }
            ["math_graph_export", name, node] => {
                graph.export_output(name, id(node)?).map_err(err)?;
                Ok(None)
            }
            ["math_graph_eval"] => {
                let values = graph.evaluate().map_err(err)?;
                let parts: Vec<String> = values.iter().map(|(k, v)| format!("{k}:{v}")).collect();
                Ok(Some(parts.join(";")))
            }
            ["math_graph_save"] => {
                graph.validate().map_err(err)?;
                let text = graph.to_text().map_err(err)?;
                self.set_project_doc(MATH_GRAPH_DOC, text)?;
                Ok(Some(MATH_GRAPH_DOC.to_string()))
            }
            ["query", "math_graph"] => graph.to_text().map(Some).map_err(err),
            _ => Err(format!(
                "unsupported math graph command or arguments: {}",
                tokens[0]
            )),
        }
    }
}
