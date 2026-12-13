use std::fmt::Write;

use nodegraph::document::{EditError, GraphDocument};
use nodegraph::eval::EvalError;
use nodegraph::format::FormatError;
use nodegraph::graph::{NodeId, Position};
use nodegraph::kind::NodeError;
use nodegraph::kinds::{DIVIDE_BY_ZERO, register_all};
use nodegraph::subgraph::{AssetSource, SubgraphError};
use nodegraph::value::Value;

struct Offset(i32);

impl AssetSource for Offset {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        if path != "ops/offset.bsg" {
            return Err(SubgraphError::MissingAsset { path: path.into() });
        }
        Ok(format!(
            "schema=1\nkind=subgraph\nnodes\n\
             3,math.constant,1,2,value={}\n7,math.add,0,0,\n\
             edges\n3.out,7.b\nexports\namount,7.a,in\nsum,7.out,out\n",
            self.0
        ))
    }
}

#[test]
fn five_hundred_nodes_recompute_only_the_edited_chain() {
    let mut text = String::from("schema=1\nkind=graph\nnodes\n");
    let mut edges = String::from("edges\n");
    for start in (0..500).step_by(10) {
        writeln!(text, "{start},math.constant,0,0,value={start}").unwrap();
        for id in start + 1..start + 10 {
            writeln!(text, "{id},math.negate,0,0,").unwrap();
            writeln!(edges, "{}.out,{id}.a", id - 1).unwrap();
        }
    }
    text.push_str(&edges);
    let mut doc = GraphDocument::open(&text, &Offset(0), &register_all).unwrap();
    assert_eq!(doc.graph().node_count(), 500);
    let demand_all = |doc: &mut GraphDocument, edited: f64| {
        for start in (0..500).step_by(10) {
            let value = if start == 230 { edited } else { start as f64 };
            assert_eq!(
                doc.evaluate(NodeId(start + 9), "out"),
                Ok(Value::F64(-value))
            );
        }
    };
    demand_all(&mut doc, 230.0);
    assert_eq!(doc.stats().calls, 500);
    doc.set_position(NodeId(233), Position { x: 1.5, y: -2.0 })
        .unwrap();
    demand_all(&mut doc, 230.0);
    assert_eq!(doc.stats().calls, 500);
    doc.set_param(NodeId(230), "value", Value::F64(999.0))
        .unwrap();
    assert_eq!(doc.dirty_nodes(), (230..240).map(NodeId).collect());
    demand_all(&mut doc, 999.0);
    assert_eq!(doc.stats().calls, 510);
    assert!(doc.dirty_nodes().is_empty());
}

#[test]
fn failed_demand_reports_the_source_and_retries_without_stale_output() {
    let text = "schema=1\nkind=graph\nnodes\n\
                0,math.constant,0,0,value=12\n1,math.constant,0,0,value=2\n\
                2,math.divide,0,0,\n3,math.negate,0,0,\n\
                edges\n0.out,2.a\n1.out,2.b\n2.out,3.a\n";
    let mut doc = GraphDocument::open(text, &Offset(0), &register_all).unwrap();
    assert_eq!(doc.evaluate(NodeId(3), "out"), Ok(Value::F64(-6.0)));
    doc.set_param(NodeId(1), "value", Value::F64(0.0)).unwrap();
    let failure = EvalError::Node {
        node: NodeId(2),
        error: NodeError::Evaluation(DIVIDE_BY_ZERO.into()),
    };
    for _ in 0..2 {
        assert_eq!(doc.evaluate(NodeId(3), "out"), Err(failure.clone()));
        assert_eq!(doc.last_error(), Some(&failure));
        assert_eq!(doc.dirty_nodes(), [NodeId(2), NodeId(3)].into());
    }
    doc.set_param(NodeId(1), "value", Value::F64(4.0)).unwrap();
    assert_eq!(doc.evaluate(NodeId(3), "out"), Ok(Value::F64(-3.0)));
    assert_eq!(doc.last_error(), None);
}

#[test]
fn asset_identity_and_fresh_reload() {
    let text = "schema=1\nkind=subgraph\nnodes\n\
                2,math.constant,0,0,value=5\n\
                9,asset/ops/offset.bsg,0,0,instance=31\n\
                42,asset/ops/offset.bsg,6,7,instance=88\n\
                edges\n2.out,9.amount\n9.sum,42.amount\nexports\ntotal,42.sum,out\n";
    let mut doc = GraphDocument::open(text, &Offset(2), &register_all).unwrap();
    doc.set_position(NodeId(9), Position { x: 0.5, y: -4.0 })
        .unwrap();
    doc.set_param(NodeId(2), "value", Value::F64(7.5)).unwrap();
    let canonical = doc.write().unwrap();
    assert_eq!(
        canonical,
        text.replace("value=5", "value=7.5")
            .replace("0,0,instance=31", "0.5,-4,instance=31")
    );
    let mut reopened = GraphDocument::open(&canonical, &Offset(2), &register_all).unwrap();
    assert_eq!(doc.graph(), reopened.graph());
    assert_eq!(reopened.evaluate(NodeId(42), "sum"), Ok(Value::F64(11.5)));
    let version = reopened.graph().version();
    assert_eq!(
        reopened.set_param(NodeId(42), "instance", Value::Int(31)),
        Err(EditError::DuplicateInstanceKey {
            type_name: "asset/ops/offset.bsg".into(),
            key: 31
        })
    );
    assert_eq!(reopened.graph().version(), version);
    let duplicate = canonical.replace("instance=88", "instance=31");
    assert_eq!(
        reopened.reload(&duplicate, &Offset(10), &register_all),
        Err(SubgraphError::DuplicateInstanceKey {
            type_name: "asset/ops/offset.bsg".into(),
            key: 31
        })
    );
    assert_eq!(reopened.write().unwrap(), canonical);
    assert_eq!(reopened.evaluate(NodeId(42), "sum"), Ok(Value::F64(11.5)));
    reopened
        .reload(&canonical, &Offset(10), &register_all)
        .unwrap();
    assert_eq!(reopened.evaluate(NodeId(42), "sum"), Ok(Value::F64(27.5)));
    assert_eq!(reopened.write().unwrap(), canonical);
}

#[test]
fn invalid_asset_exports_cannot_replace_a_working_document() {
    let working = "schema=1\nkind=graph\nnodes\n4,math.constant,0,0,value=3\nedges\n";
    let mut doc = GraphDocument::open(working, &Offset(1), &register_all).unwrap();
    assert_eq!(doc.evaluate(NodeId(4), "out"), Ok(Value::F64(3.0)));
    let input_only =
        "schema=1\nkind=subgraph\nnodes\n0,math.negate,0,0,\nedges\nexports\nx,0.a,in\n";
    assert_eq!(
        doc.reload(input_only, &Offset(1), &register_all),
        Err(SubgraphError::NotAsset {
            path: String::new()
        })
    );
    let connected = "schema=1\nkind=subgraph\nnodes\n0,math.constant,0,0,value=1\n\
                     4,math.negate,0,0,\nedges\n0.out,4.a\nexports\nx,4.a,in\ny,4.out,out\n";
    assert_eq!(
        doc.reload(connected, &Offset(1), &register_all),
        Err(SubgraphError::ExportedInputConnected {
            path: String::new(),
            export: "x".into()
        })
    );
    assert_eq!(doc.write().unwrap(), working);
    assert_eq!(doc.evaluate(NodeId(4), "out"), Ok(Value::F64(3.0)));
    assert_eq!(doc.stats().calls, 1);
}

#[test]
fn instance_keys_need_room_for_a_successor_in_each_document() {
    let asset = "schema=1\nkind=subgraph\nnodes\n0,asset/ops/offset.bsg,0,0,instance=1\n\
                 edges\nexports\nx,0.amount,in\ny,0.sum,out\n";
    let mut doc = GraphDocument::open(asset, &Offset(1), &register_all).unwrap();
    let last = i64::MAX - 1;
    doc.set_param(NodeId(0), "instance", Value::Int(last))
        .unwrap();
    assert_eq!(
        doc.set_param(NodeId(0), "instance", Value::Int(i64::MAX)),
        Err(EditError::InstanceKeyExhausted {
            type_name: "asset/ops/offset.bsg".into()
        })
    );
    let invalid = asset.replace("instance=1", &format!("instance={}", i64::MAX));
    let err = SubgraphError::Kind(NodeError::Evaluation(
        "asset/ops/offset.bsg instance key has no Int successor".into(),
    ));
    assert_eq!(
        doc.reload(&invalid, &Offset(1), &register_all),
        Err(err.clone())
    );
    struct Nested(String);
    impl AssetSource for Nested {
        fn read(&self, path: &str) -> Result<String, SubgraphError> {
            match path {
                "wrapper.bsg" => Ok(self.0.clone()),
                _ => Offset(1).read(path),
            }
        }
    }
    let outer = "schema=1\nkind=graph\nnodes\n0,asset/wrapper.bsg,0,0,instance=1\nedges\n";
    assert_eq!(doc.reload(outer, &Nested(invalid), &register_all), Err(err));
    assert_eq!(
        doc.write().unwrap(),
        asset.replace("instance=1", &format!("instance={last}"))
    );
}

#[test]
fn unsupported_schema_is_refused() {
    assert!(matches!(
        GraphDocument::open(
            "schema=2\nkind=graph\nnodes\nedges\n",
            &Offset(0),
            &register_all
        ),
        Err(SubgraphError::Format {
            error: FormatError::UnknownVersion { .. },
            ..
        })
    ));
}
