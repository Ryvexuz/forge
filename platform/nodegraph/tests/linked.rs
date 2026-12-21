use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use nodegraph::document::GraphDocument;
use nodegraph::eval::Evaluator;
use nodegraph::graph::{Graph, NodeId, PortDir, Position};
use nodegraph::kind::{KindRegistry, NodeError, NodeKind, ParamDesc, PortDesc};
use nodegraph::kinds::register_all;
use nodegraph::linked::{
    LinkedError, LinkedInstanceIndex, StalenessKind, asset_version, reload_document_recursive,
    reload_linked_recursive, reload_loaded_recursive,
};
use nodegraph::subgraph::{
    AssetSource, BaseKinds, SubgraphError, load_graph, save_asset,
};
use nodegraph::value::{Value, ValueType};

const ZERO: Position = Position { x: 0.0, y: 0.0 };

#[derive(Default)]
struct MapSource(RefCell<BTreeMap<String, String>>);

impl MapSource {
    fn put(&self, path: &str, text: &str) {
        self.0.borrow_mut().insert(path.into(), text.into());
    }
}

impl AssetSource for MapSource {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        self.0
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| SubgraphError::MissingAsset { path: path.into() })
    }
}

struct AddConstant {
    count: Rc<Cell<u64>>,
    inputs: Vec<PortDesc>,
    outputs: Vec<PortDesc>,
    params: Vec<ParamDesc>,
}

impl NodeKind for AddConstant {
    fn type_name(&self) -> &str {
        "t.add_constant"
    }
    fn inputs(&self) -> &[PortDesc] {
        &self.inputs
    }
    fn outputs(&self) -> &[PortDesc] {
        &self.outputs
    }
    fn params(&self) -> &[ParamDesc] {
        &self.params
    }
    fn eval(&self, params: &[Value], inputs: &[Value]) -> Result<Vec<Value>, NodeError> {
        if let ([Value::F64(k)], [Value::F64(a)]) = (params, inputs) {
            let value = a + k;
            if a.is_finite() && k.is_finite() && value.is_finite() {
                self.count.set(self.count.get() + 1);
                return Ok(vec![Value::F64(value)]);
            }
        }
        Err(NodeError::Evaluation("invalid arguments".into()))
    }
}

fn counting_base(count: Rc<Cell<u64>>) -> impl Fn(&mut KindRegistry) -> Result<(), NodeError> {
    move |registry| {
        register_all(registry)?;
        let port = |name: &str| PortDesc {
            name: name.into(),
            value_type: ValueType::F64,
        };
        registry.add(Box::new(AddConstant {
            count: count.clone(),
            inputs: vec![port("a")],
            outputs: vec![port("out")],
            params: vec![ParamDesc {
                name: "k".into(),
                value_type: ValueType::F64,
            }],
        }))
    }
}

fn add_offset_asset(offset: f64) -> String {
    let mut reg = KindRegistry::new();
    register_all(&mut reg).unwrap();
    let mut g = Graph::new();
    let k = g
        .add_node(&reg, "math.constant", vec![Value::F64(offset)], ZERO)
        .unwrap();
    let add = g.add_node(&reg, "math.add", vec![], ZERO).unwrap();
    g.connect(k, "out", add, "b").unwrap();
    g.export("x", add, "a", PortDir::Input).unwrap();
    g.export("y", add, "out", PortDir::Output).unwrap();
    save_asset(&g).unwrap()
}

fn add_offset_counting_asset(offset: f64, base: BaseKinds<'_>) -> String {
    let mut reg = KindRegistry::new();
    base(&mut reg).unwrap();
    let mut g = Graph::new();
    let op = g
        .add_node(&reg, "t.add_constant", vec![Value::F64(offset)], ZERO)
        .unwrap();
    g.export("x", op, "a", PortDir::Input).unwrap();
    g.export("y", op, "out", PortDir::Output).unwrap();
    save_asset(&g).unwrap()
}

fn wrapper_asset(child_path: &str) -> String {
    format!(
        "schema=1\nkind=subgraph\nnodes\n0,asset/{child_path},0,0,instance=0\nedges\nexports\nx,0.x,in\ny,0.y,out\n"
    )
}

fn wrapper_plus_offset_asset(child_path: &str, extra: f64) -> String {
    format!(
        "schema=1\nkind=subgraph\nnodes\n\
         0,asset/{child_path},0,0,instance=0\n\
         1,math.constant,0,0,value={extra}\n\
         2,math.add,0,0,\n\
         edges\n\
         0.y,2.a\n\
         1.out,2.b\n\
         exports\n\
         x,0.x,in\n\
         y,2.out,out\n"
    )
}

fn eval_f64(
    graph: &Graph,
    registry: &KindRegistry,
    evaluator: &mut Evaluator,
    node: NodeId,
    port: &str,
) -> f64 {
    match evaluator.evaluate(graph, registry, (node, port)).unwrap() {
        Value::F64(v) => v,
        other => panic!("expected F64, got {other:?}"),
    }
}

#[test]
fn asset_version_is_deterministic_sha256() {
    // NIST FIPS 180-4 SHA-256 test vectors.
    assert_eq!(
        asset_version(""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        asset_version("abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );

    let a1 = add_offset_asset(1.0);
    let a2 = add_offset_asset(2.0);
    let v1 = asset_version(&a1);
    assert_eq!(v1.len(), 64);
    assert!(v1.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert_eq!(v1, asset_version(&a1));
    assert_ne!(v1, asset_version(&a2));
}

#[test]
fn index_scan_maps_direct_and_nested_assets_and_versions() {
    let source = MapSource::default();
    let leaf = add_offset_asset(3.0);
    let mid = wrapper_asset("leaf.bsg");
    let outer_asset = wrapper_asset("mid.bsg");
    source.put("leaf.bsg", &leaf);
    source.put("mid.bsg", &mid);
    source.put("outer.bsg", &outer_asset);

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=10\n\
               1,asset/outer.bsg,0,0,instance=0\n\
               2,asset/outer.bsg,0,0,instance=1\n\
               3,asset/leaf.bsg,0,0,instance=0\n\
               edges\n\
               0.out,1.x\n\
               0.out,2.x\n\
               0.out,3.x\n";

    let loaded = load_graph(top, &source, &register_all).unwrap();
    let index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();

    assert_eq!(index.instance_count(), 3);
    assert_eq!(index.asset_count(), 3);
    assert_eq!(index.version_of("leaf.bsg"), Some(asset_version(&leaf).as_str()));
    assert_eq!(index.version_of("mid.bsg"), Some(asset_version(&mid).as_str()));
    assert_eq!(
        index.version_of("outer.bsg"),
        Some(asset_version(&outer_asset).as_str())
    );
    assert_eq!(index.instance(NodeId(0)), None);
    assert_eq!(index.instance(NodeId(1)).unwrap().path, "outer.bsg");
    assert_eq!(index.instance(NodeId(3)).unwrap().path, "leaf.bsg");

    // Bottom-up order places nested leaves before their dependents.
    assert_eq!(index.bottom_up_order(), &["leaf.bsg", "mid.bsg", "outer.bsg"]);
    assert_eq!(
        index.direct_instances_for_asset("outer.bsg"),
        &[NodeId(1), NodeId(2)]
    );
    assert_eq!(index.direct_instances_for_asset("mid.bsg"), &[]);
    assert_eq!(index.direct_instances_for_asset("leaf.bsg"), &[NodeId(3)]);
    // All three outer instances depend on leaf.bsg (1 & 2 transitively, 3 directly).
    assert_eq!(
        index.instances_for_asset("leaf.bsg"),
        vec![NodeId(1), NodeId(2), NodeId(3)]
    );
    assert_eq!(
        index.instances_for_asset("mid.bsg"),
        vec![NodeId(1), NodeId(2)]
    );

    let report = index.detect_staleness(&source).unwrap();
    assert!(!report.is_stale());
}

#[test]
fn direct_staleness_detection_and_reload_preserves_unrelated_caches() {
    let count = Rc::new(Cell::new(0));
    let base = counting_base(count.clone());
    let source = MapSource::default();
    source.put("a.bsg", &add_offset_counting_asset(5.0, &base));
    source.put("b.bsg", &add_offset_counting_asset(20.0, &base));

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=2\n\
               1,asset/a.bsg,0,0,instance=0\n\
               2,asset/b.bsg,0,0,instance=0\n\
               edges\n\
               0.out,1.x\n\
               0.out,2.x\n";

    let loaded = load_graph(top, &source, &base).unwrap();
    let mut index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();
    let mut eval = Evaluator::new();

    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 7.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 22.0);
    assert_eq!(count.replace(0), 2);

    // Edit only a.bsg.
    source.put("a.bsg", &add_offset_counting_asset(100.0, &base));
    let stale = index.detect_staleness(&source).unwrap();
    assert!(stale.is_stale());
    assert_eq!(stale.stale_asset_paths(), vec!["a.bsg"]);
    assert_eq!(stale.directly_stale_instances().len(), 1);
    assert_eq!(stale.directly_stale_instances()[0].node, NodeId(1));
    assert_eq!(stale.directly_stale_instances()[0].kind, StalenessKind::Direct);
    assert!(stale.transitively_stale_instances().is_empty());

    let reload = reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &base).unwrap();
    assert!(reload.any_reloaded());
    assert_eq!(reload.reloaded_assets, vec!["a.bsg"]);
    assert_eq!(reload.reloaded_handles, vec!["a.bsg"]);
    assert_eq!(reload.invalidated_instances, vec![NodeId(1)]);

    // Only NodeId(1) is dirty; NodeId(2) remains cached.
    assert_eq!(eval.dirty_nodes(&loaded.graph), BTreeSet::from([NodeId(1)]));
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 102.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 22.0);
    assert_eq!(count.replace(0), 1);

    // Subsequent staleness check and reload are clean no-ops.
    assert!(!index.detect_staleness(&source).unwrap().is_stale());
    let noop = reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &base).unwrap();
    assert!(!noop.any_reloaded());
}

#[test]
fn two_level_nested_transitive_staleness_and_bottom_up_reload() {
    let source = MapSource::default();
    source.put("leaf.bsg", &add_offset_asset(3.0));
    source.put("mid.bsg", &wrapper_plus_offset_asset("leaf.bsg", 10.0));
    source.put("other.bsg", &add_offset_asset(1.0));

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=5\n\
               1,asset/mid.bsg,0,0,instance=0\n\
               2,asset/leaf.bsg,0,0,instance=0\n\
               3,asset/other.bsg,0,0,instance=0\n\
               edges\n\
               0.out,1.x\n\
               0.out,2.x\n\
               0.out,3.x\n";

    let loaded = load_graph(top, &source, &register_all).unwrap();
    let mut index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();
    let mut eval = Evaluator::new();

    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 18.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 8.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(3), "y"), 6.0);

    // Edit nested leaf.bsg (3.0 -> 30.0). mid.bsg is untouched on disk.
    source.put("leaf.bsg", &add_offset_asset(30.0));

    let stale = index.detect_staleness(&source).unwrap();
    assert!(stale.is_stale());
    assert_eq!(stale.stale_asset_paths(), vec!["leaf.bsg", "mid.bsg"]);
    assert_eq!(stale.stale_node_ids(), BTreeSet::from([NodeId(1), NodeId(2)]));

    let inst_mid = stale
        .stale_instances
        .iter()
        .find(|i| i.node == NodeId(1))
        .unwrap();
    assert_eq!(inst_mid.kind, StalenessKind::Transitive);
    assert_eq!(inst_mid.changed_dependencies, vec!["leaf.bsg"]);

    let inst_leaf = stale
        .stale_instances
        .iter()
        .find(|i| i.node == NodeId(2))
        .unwrap();
    assert_eq!(inst_leaf.kind, StalenessKind::Direct);
    assert!(inst_leaf.changed_dependencies.is_empty());

    // Bottom-up reload updates leaf.bsg first, then mid.bsg.
    let report = reload_linked_recursive(
        &mut index,
        &loaded.graph,
        &loaded.assets,
        &mut eval,
        &source,
        &register_all,
    )
    .unwrap();
    assert_eq!(report.reloaded_assets, vec!["leaf.bsg", "mid.bsg"]);
    assert_eq!(report.reloaded_handles, vec!["leaf.bsg", "mid.bsg"]);
    assert_eq!(report.invalidated_instances, vec![NodeId(1), NodeId(2)]);
    assert_eq!(
        eval.dirty_nodes(&loaded.graph),
        BTreeSet::from([NodeId(1), NodeId(2)])
    );

    // Edits propagated cleanly to both direct and nested outer instances.
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 45.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 35.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(3), "y"), 6.0);
    assert!(!index.detect_staleness(&source).unwrap().is_stale());
}

#[test]
fn three_level_nested_and_diamond_propagation() {
    let source = MapSource::default();
    source.put("l3.bsg", &add_offset_asset(2.0));
    source.put("l2a.bsg", &wrapper_plus_offset_asset("l3.bsg", 10.0));
    source.put("l2b.bsg", &wrapper_plus_offset_asset("l3.bsg", 20.0));
    // l1.bsg forms a diamond: input x feeds both l2a and l2b, outputs summed.
    let l1_text = "schema=1\nkind=subgraph\nnodes\n\
                   0,asset/l2a.bsg,0,0,instance=0\n\
                   1,asset/l2b.bsg,0,0,instance=0\n\
                   2,math.add,0,0,\n\
                   edges\n\
                   0.y,2.a\n\
                   1.y,2.b\n\
                   exports\n\
                   xa,0.x,in\n\
                   xb,1.x,in\n\
                   y,2.out,out\n";
    source.put("l1.bsg", l1_text);

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=1\n\
               1,math.constant,0,0,value=4\n\
               2,asset/l1.bsg,0,0,instance=0\n\
               3,asset/l1.bsg,0,0,instance=1\n\
               edges\n\
               0.out,2.xa\n\
               0.out,2.xb\n\
               1.out,3.xa\n\
               1.out,3.xb\n";

    let loaded = load_graph(top, &source, &register_all).unwrap();
    let mut index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();
    let mut eval = Evaluator::new();

    // l1(1, 1) = (1+2+10) + (1+2+20) = 13 + 23 = 36
    // l1(4, 4) = (4+2+10) + (4+2+20) = 16 + 26 = 42
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 36.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(3), "y"), 42.0);

    // Edit deepest 3rd-level leaf l3.bsg (2.0 -> 100.0).
    source.put("l3.bsg", &add_offset_asset(100.0));

    let stale = index.detect_staleness(&source).unwrap();
    assert!(stale.is_stale());
    assert_eq!(
        stale.stale_asset_paths(),
        vec!["l3.bsg", "l2a.bsg", "l2b.bsg", "l1.bsg"]
    );
    assert_eq!(stale.transitively_stale_instances().len(), 2);
    for inst in stale.transitively_stale_instances() {
        assert_eq!(inst.kind, StalenessKind::Transitive);
        assert_eq!(inst.changed_dependencies, vec!["l3.bsg"]);
    }

    let report = reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all).unwrap();
    assert_eq!(
        report.reloaded_assets,
        vec!["l3.bsg", "l2a.bsg", "l2b.bsg", "l1.bsg"]
    );
    assert_eq!(report.reloaded_handles, vec!["l1.bsg"]);
    assert_eq!(report.invalidated_instances, vec![NodeId(2), NodeId(3)]);

    // l1(1, 1) = (1+100+10) + (1+100+20) = 111 + 121 = 232
    // l1(4, 4) = (4+100+10) + (4+100+20) = 114 + 124 = 238
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 232.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(3), "y"), 238.0);
    assert!(!index.detect_staleness(&source).unwrap().is_stale());

    // Edit BOTH l3.bsg and l1.bsg simultaneously -> DirectAndTransitive.
    source.put("l3.bsg", &add_offset_asset(5.0));
    source.put("l1.bsg", &l1_text.replace("math.add", "math.subtract"));
    let both = index.detect_staleness(&source).unwrap();
    assert_eq!(both.stale_instances[0].kind, StalenessKind::DirectAndTransitive);
    assert_eq!(both.stale_instances[0].changed_dependencies, vec!["l3.bsg"]);

    reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all).unwrap();
    // (1+5+10) - (1+5+20) = 16 - 26 = -10
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), -10.0);
}

#[test]
fn ports_changed_direct_reports_affected_instances_without_partial_swap() {
    let source = MapSource::default();
    let good_v1 = add_offset_asset(1.0);
    let bad_v1 = add_offset_asset(10.0);
    source.put("good.bsg", &good_v1);
    source.put("bad.bsg", &bad_v1);

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=5\n\
               1,asset/good.bsg,0,0,instance=0\n\
               2,asset/bad.bsg,0,0,instance=0\n\
               3,asset/bad.bsg,0,0,instance=1\n\
               edges\n\
               0.out,1.x\n\
               0.out,2.x\n\
               0.out,3.x\n";

    let loaded = load_graph(top, &source, &register_all).unwrap();
    let mut index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();
    let index_before = index.clone();
    let mut eval = Evaluator::new();

    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 6.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 15.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(3), "y"), 15.0);

    // Edit good.bsg validly (1.0 -> 99.0) AND break bad.bsg's output port name (y -> z).
    source.put("good.bsg", &add_offset_asset(99.0));
    source.put("bad.bsg", &bad_v1.replace("y,1.out,out", "z,1.out,out"));

    let err = reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all)
        .unwrap_err();
    let LinkedError::PortsChanged(changes) = err else {
        panic!("expected PortsChanged, got {err:?}");
    };
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "bad.bsg");
    assert_eq!(changes[0].affected_instances, vec![NodeId(2), NodeId(3)]);
    assert_eq!(
        changes[0].previous_outputs,
        vec![PortDesc {
            name: "y".into(),
            value_type: ValueType::F64
        }]
    );
    assert_eq!(
        changes[0].current_outputs,
        vec![PortDesc {
            name: "z".into(),
            value_type: ValueType::F64
        }]
    );

    // Atomicity check: index untouched, evaluator untouched, and even after
    // forcing re-evaluation, NEITHER good.bsg nor bad.bsg was partially swapped!
    assert_eq!(index, index_before);
    assert!(eval.dirty_nodes(&loaded.graph).is_empty());
    eval.invalidate(NodeId(1));
    eval.invalidate(NodeId(2));
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 6.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 15.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(3), "y"), 15.0);
}

#[test]
fn ports_changed_nested_reports_outer_instances_and_allows_coordinated_refactor() {
    let source = MapSource::default();
    let leaf_v1 = add_offset_asset(4.0);
    source.put("leaf.bsg", &leaf_v1);
    source.put("mid.bsg", &wrapper_asset("leaf.bsg"));
    source.put("outer.bsg", &wrapper_asset("mid.bsg"));

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=6\n\
               1,asset/outer.bsg,0,0,instance=0\n\
               edges\n\
               0.out,1.x\n";

    let loaded = load_graph(top, &source, &register_all).unwrap();
    let mut index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();
    let mut eval = Evaluator::new();

    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 10.0);

    // Case A: Nested leaf renames output y -> z while mid and outer are unchanged.
    source.put("leaf.bsg", &leaf_v1.replace("y,1.out,out", "z,1.out,out"));
    let err = reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all)
        .unwrap_err();
    let LinkedError::PortsChanged(changes) = err else {
        panic!("expected PortsChanged for renamed nested output, got {err:?}");
    };
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].path, "leaf.bsg");
    assert_eq!(changes[0].affected_instances, vec![NodeId(1)]);

    // Graph remains intact and evaluable.
    eval.invalidate(NodeId(1));
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 10.0);

    // Case B: Nested leaf adds a second input port while mid is unchanged
    // (must fail with PortsChanged rather than reloading into a runtime UnconnectedInput).
    let two_input_leaf = "schema=1\nkind=subgraph\nnodes\n\
                          0,math.add,0,0,\n\
                          edges\n\
                          exports\n\
                          w,0.b,in\n\
                          x,0.a,in\n\
                          y,0.out,out\n";
    source.put("leaf.bsg", two_input_leaf);
    let err = reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all)
        .unwrap_err();
    let LinkedError::PortsChanged(changes) = err else {
        panic!("expected PortsChanged for added nested input, got {err:?}");
    };
    assert_eq!(changes[0].path, "leaf.bsg");
    assert_eq!(changes[0].affected_instances, vec![NodeId(1)]);
    eval.invalidate(NodeId(1));
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 10.0);

    // Case C: Coordinated refactor — leaf renames y -> z AND mid adapts to read 0.z
    // while keeping mid's own external interface (x -> y) unchanged.
    source.put(
        "leaf.bsg",
        &add_offset_asset(50.0).replace("y,1.out,out", "z,1.out,out"),
    );
    source.put(
        "mid.bsg",
        "schema=1\nkind=subgraph\nnodes\n\
         0,asset/leaf.bsg,0,0,instance=0\n\
         edges\n\
         exports\n\
         x,0.x,in\n\
         y,0.z,out\n",
    );
    let report =
        reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all).unwrap();
    assert_eq!(report.reloaded_assets, vec!["leaf.bsg", "mid.bsg", "outer.bsg"]);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 56.0);
}

#[test]
fn cycle_and_depth_rejection_fail_closed_preserving_graph() {
    let source = MapSource::default();
    source.put("l3.bsg", &add_offset_asset(7.0));
    source.put("l2.bsg", &wrapper_asset("l3.bsg"));
    source.put("l1.bsg", &wrapper_asset("l2.bsg"));

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=3\n\
               1,asset/l1.bsg,0,0,instance=0\n\
               edges\n\
               0.out,1.x\n";

    let loaded = load_graph(top, &source, &register_all).unwrap();
    let mut index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();
    let mut eval = Evaluator::new();
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 10.0);

    // Introduce 3-level cycle: l1 -> l2 -> l3 -> l1.
    source.put("l3.bsg", &wrapper_asset("l1.bsg"));
    let expected_cycle = SubgraphError::Recursion {
        chain: vec![
            "l1.bsg".into(),
            "l2.bsg".into(),
            "l3.bsg".into(),
            "l1.bsg".into(),
        ],
    };
    assert_eq!(index.detect_staleness(&source), Err(expected_cycle.clone()));
    assert_eq!(
        reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all),
        Err(LinkedError::Subgraph(expected_cycle))
    );

    // Introduce direct self-cycle: l2 -> l2.
    source.put("l3.bsg", &add_offset_asset(7.0));
    source.put("l2.bsg", &wrapper_asset("l2.bsg"));
    assert_eq!(
        index.detect_staleness(&source),
        Err(SubgraphError::Recursion {
            chain: vec!["l1.bsg".into(), "l2.bsg".into(), "l2.bsg".into()],
        })
    );

    // Introduce depth > MAX_DEPTH (9 levels).
    source.put("l2.bsg", &wrapper_asset("l3.bsg"));
    source.put("l3.bsg", &wrapper_asset("l4.bsg"));
    source.put("l4.bsg", &wrapper_asset("l5.bsg"));
    source.put("l5.bsg", &wrapper_asset("l6.bsg"));
    source.put("l6.bsg", &wrapper_asset("l7.bsg"));
    source.put("l7.bsg", &wrapper_asset("l8.bsg"));
    source.put("l8.bsg", &wrapper_asset("l9.bsg"));
    source.put("l9.bsg", &add_offset_asset(1.0));
    assert!(matches!(
        index.detect_staleness(&source),
        Err(SubgraphError::TooDeep { chain }) if chain.len() == 9
    ));
    assert!(matches!(
        reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all),
        Err(LinkedError::Subgraph(SubgraphError::TooDeep { chain })) if chain.len() == 9
    ));

    // After all failed checks/reloads, the live graph still evaluates cleanly.
    assert!(eval.dirty_nodes(&loaded.graph).is_empty());
    eval.invalidate(NodeId(1));
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 10.0);
}

#[test]
fn reload_document_recursive_handles_nested_edits_and_ports_changed() {
    let source = MapSource::default();
    source.put("leaf.bsg", &add_offset_asset(5.0));
    source.put("mid.bsg", &wrapper_plus_offset_asset("leaf.bsg", 2.0));

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=10\n\
               1,asset/mid.bsg,0,0,instance=0\n\
               edges\n\
               0.out,1.x\n";

    let mut doc = GraphDocument::open(top, &source, &register_all).unwrap();
    let mut index = LinkedInstanceIndex::scan(doc.graph(), &source).unwrap();

    assert_eq!(doc.evaluate(NodeId(1), "y"), Ok(Value::F64(17.0)));
    let calls_before = doc.stats().calls;

    // Fresh reload is a no-op and preserves document evaluator cache.
    let noop = reload_document_recursive(&mut index, &mut doc, &source, &register_all).unwrap();
    assert!(!noop.any_reloaded());
    assert_eq!(doc.evaluate(NodeId(1), "y"), Ok(Value::F64(17.0)));
    assert_eq!(doc.stats().calls, calls_before);

    // Edit nested leaf and reload document.
    source.put("leaf.bsg", &add_offset_asset(40.0));
    let report = reload_document_recursive(&mut index, &mut doc, &source, &register_all).unwrap();
    assert_eq!(report.reloaded_assets, vec!["leaf.bsg", "mid.bsg"]);
    assert_eq!(report.invalidated_instances, vec![NodeId(1)]);
    assert_eq!(doc.evaluate(NodeId(1), "y"), Ok(Value::F64(52.0)));

    // PortsChanged on nested leaf rejects without corrupting document.
    source.put(
        "leaf.bsg",
        &add_offset_asset(40.0).replace("y,1.out,out", "z,1.out,out"),
    );
    let err = reload_document_recursive(&mut index, &mut doc, &source, &register_all).unwrap_err();
    assert!(matches!(err, LinkedError::PortsChanged(ref v) if v[0].path == "leaf.bsg"));
    assert_eq!(doc.evaluate(NodeId(1), "y"), Ok(Value::F64(52.0)));
}

#[test]
fn empty_graph_and_retargeted_nested_dependency() {
    let source = MapSource::default();
    let empty_top = "schema=1\nkind=graph\nnodes\n0,math.constant,0,0,value=9\nedges\n";
    let loaded_empty = load_graph(empty_top, &source, &register_all).unwrap();
    let mut empty_index = LinkedInstanceIndex::scan(&loaded_empty.graph, &source).unwrap();
    let mut eval = Evaluator::new();
    assert_eq!(empty_index.instance_count(), 0);
    assert_eq!(empty_index.asset_count(), 0);
    assert!(!empty_index.detect_staleness(&source).unwrap().is_stale());
    assert!(
        !reload_loaded_recursive(&mut empty_index, &loaded_empty, &mut eval, &source, &register_all)
            .unwrap()
            .any_reloaded()
    );

    // Retarget mid.bsg from leaf_a.bsg to brand-new leaf_b.bsg, then edit leaf_b.bsg.
    source.put("leaf_a.bsg", &add_offset_asset(1.0));
    source.put("leaf_b.bsg", &add_offset_asset(10.0));
    source.put("mid.bsg", &wrapper_asset("leaf_a.bsg"));
    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=5\n\
               1,asset/mid.bsg,0,0,instance=0\n\
               edges\n\
               0.out,1.x\n";
    let loaded = load_graph(top, &source, &register_all).unwrap();
    let mut index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();
    let mut eval = Evaluator::new();
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 6.0);

    source.put("mid.bsg", &wrapper_asset("leaf_b.bsg"));
    reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all).unwrap();
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 15.0);
    assert!(index.asset("leaf_a.bsg").is_none());
    assert!(index.asset("leaf_b.bsg").is_some());

    // Subsequent edit to leaf_b.bsg is detected as transitive staleness and propagates.
    source.put("leaf_b.bsg", &add_offset_asset(25.0));
    let stale = index.detect_staleness(&source).unwrap();
    assert_eq!(stale.stale_instances[0].kind, StalenessKind::Transitive);
    assert_eq!(stale.stale_instances[0].changed_dependencies, vec!["leaf_b.bsg"]);
    reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all).unwrap();
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 30.0);
}

#[test]
fn missing_handle_and_format_errors_fail_atomically() {
    let source = MapSource::default();
    source.put("a.bsg", &add_offset_asset(1.0));
    source.put("b.bsg", &add_offset_asset(2.0));

    let top = "schema=1\nkind=graph\nnodes\n\
               0,math.constant,0,0,value=10\n\
               1,asset/a.bsg,0,0,instance=0\n\
               2,asset/b.bsg,0,0,instance=0\n\
               edges\n\
               0.out,1.x\n\
               0.out,2.x\n";

    let loaded = load_graph(top, &source, &register_all).unwrap();
    let mut index = LinkedInstanceIndex::scan(&loaded.graph, &source).unwrap();
    let mut eval = Evaluator::new();

    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 11.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 12.0);

    // Edit both a.bsg (valid) and b.bsg (invalid schema).
    source.put("a.bsg", &add_offset_asset(50.0));
    source.put("b.bsg", "schema=99\nkind=subgraph\nnodes\nedges\nexports\n");
    assert!(matches!(
        reload_loaded_recursive(&mut index, &loaded, &mut eval, &source, &register_all),
        Err(LinkedError::Subgraph(SubgraphError::Format { path, .. })) if path == "b.bsg"
    ));

    // Neither a.bsg nor b.bsg was swapped.
    eval.invalidate(NodeId(1));
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 11.0);
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(2), "y"), 12.0);

    // Missing handle in slice also fails atomically before mutating anything.
    source.put("b.bsg", &add_offset_asset(20.0));
    let partial_handles = vec![loaded.assets[0].clone()];
    assert_eq!(
        reload_linked_recursive(
            &mut index,
            &loaded.graph,
            &partial_handles,
            &mut eval,
            &source,
            &register_all,
        ),
        Err(LinkedError::MissingHandle {
            path: "b.bsg".into()
        })
    );
    eval.invalidate(NodeId(1));
    assert_eq!(eval_f64(&loaded.graph, &loaded.registry, &mut eval, NodeId(1), "y"), 11.0);
}
