use nodegraph::document::{EditError, GraphDocument};
use nodegraph::editor::{self, Editor};
use nodegraph::graph::{GraphError, NodeId, Position};
use nodegraph::kind::NodeError;
use nodegraph::kinds::register_all;
use nodegraph::subgraph::{AssetSource, SubgraphError};
use nodegraph::value::{ImageBuf, Value};

const AT: Position = Position { x: 4., y: 7. };
const EMPTY: &str = "schema=1\nkind=graph\nnodes\nedges\n";
const PATH: &str = "ops/transform.bsg";

struct Library(String);
impl AssetSource for Library {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        if path == PATH && !self.0.is_empty() {
            Ok(self.0.clone())
        } else {
            Err(SubgraphError::MissingAsset { path: path.into() })
        }
    }
}
fn blank() -> GraphDocument {
    GraphDocument::open(EMPTY, &Library(String::new()), &register_all).unwrap()
}
fn rewired(image: bool) {
    let mut doc = blank();
    let source = if image {
        "image.solid"
    } else {
        "math.constant"
    };
    let op = if image { "image.invert" } else { "math.negate" };
    let params = |v| {
        if image {
            vec![Value::Int(4), Value::Int(2), Value::F64(v)]
        } else {
            vec![Value::F64(v)]
        }
    };
    let expected = |v: f64| {
        if image {
            Value::Image(ImageBuf {
                width: 4,
                height: 2,
                pixels: vec![(1. - v) as f32; 8],
            })
        } else {
            Value::F64(-v)
        }
    };
    let (a, b, out) = doc
        .edit(|e| {
            let a = e.add_node(source, params(0.25), AT)?;
            let b = e.add_node(source, params(0.875), AT)?;
            let out = e.add_node(op, vec![], AT)?;
            e.connect(a, "out", out, "a")?;
            Ok((a, b, out))
        })
        .unwrap();
    assert_eq!(doc.undo_len(), 1);
    assert_eq!(doc.graph().node(out).unwrap().inputs[0].name, "a");
    assert_eq!(doc.evaluate(out, "out"), Ok(expected(0.25)));
    let original = doc.write().unwrap();
    doc.edit(|e| {
        e.disconnect(out, "a")?;
        e.connect(b, "out", out, "a")
    })
    .unwrap();
    let changed = doc.write().unwrap();
    assert_ne!(original, changed);
    assert_eq!(doc.evaluate(out, "out"), Ok(expected(0.875)));
    assert_eq!(doc.undo(), Ok(true));
    assert_eq!(doc.write().unwrap(), original);
    assert_eq!(doc.evaluate(out, "out"), Ok(expected(0.25)));
    assert_eq!(doc.redo(), Ok(true));
    assert_eq!(doc.write().unwrap(), changed);
    assert_eq!(doc.evaluate(out, "out"), Ok(expected(0.875)));

    // Reuse a terminal node as an asset twice, with different inputs, and
    // demand both after reload. Instance keys and private results stay distinct.
    let asset = doc.group_asset(&[out]).unwrap();
    let input = format!("in_{}_a", out.0);
    let output = format!("out_{}_out", out.0);
    assert!(asset.contains(&format!("{input},{}.a,in", out.0)));
    assert!(asset.contains(&format!("{output},{}.out,out", out.0)));
    let library = Library(asset);
    doc.register_asset(PATH, &library, &register_all).unwrap();
    assert_eq!(doc.undo_len(), 2);
    let (x, y) = doc
        .edit(|e| {
            let x = e.add_instance(PATH, AT)?;
            let y = e.add_instance(PATH, AT)?;
            e.connect(a, "out", x, &input)?;
            e.connect(b, "out", y, &input)?;
            Ok((x, y))
        })
        .unwrap();
    let written = doc.write().unwrap();
    assert_eq!(doc.evaluate(x, &output), Ok(expected(0.25)));
    assert_eq!(doc.evaluate(y, &output), Ok(expected(0.875)));
    let history = doc.undo_len();
    assert!(matches!(
        doc.edit(|e| e.set_param(y, "instance", Value::Int(0))),
        Err(EditError::DuplicateInstanceKey { key: 0, .. })
    ));
    assert!(
        doc.edit(|e| e.set_param(y, "instance", Value::Int(i64::MAX)))
            .is_err()
    );
    assert_eq!(doc.undo_len(), history);
    assert_eq!(doc.write().unwrap(), written);
    doc.undo().unwrap();
    assert_eq!(doc.write().unwrap(), changed);
    doc.redo().unwrap();
    assert_eq!(doc.write().unwrap(), written);
    let mut reopened = GraphDocument::open(&written, &library, &register_all).unwrap();
    assert_eq!(reopened.write().unwrap(), written);
    assert_eq!(reopened.undo_len(), 0);
    assert_eq!(reopened.evaluate(out, "out"), Ok(expected(0.875)));
    assert_eq!(reopened.evaluate(y, &output), Ok(expected(0.875)));
    assert_eq!(reopened.evaluate(x, &output), Ok(expected(0.25)));
    println!(
        "kind={source} rewire=0.25->0.875 instance_a={x:?} instance_b={y:?} canonical_bytes={}",
        written.len()
    );
}

#[test]
fn math_rewire_group_and_reopen() {
    rewired(false)
}
#[test]
fn image_rewire_group_and_reopen() {
    rewired(true)
}

#[test]
fn failed_batches_preserve_edges_revisions_cached_results_and_redo() {
    let mut doc = blank();
    let (a, b, c, image) = doc
        .edit(|e| {
            let a = e.add_node("math.constant", vec![Value::F64(12.)], AT)?;
            let b = e.add_node("math.negate", vec![], AT)?;
            let c = e.add_node("math.negate", vec![], AT)?;
            let image = e.add_node("image.gradient", vec![Value::Int(2), Value::Int(2)], AT)?;
            e.connect(a, "out", b, "a")?;
            e.connect(b, "out", c, "a")?;
            Ok((a, b, c, image))
        })
        .unwrap();
    doc.set_param(a, "value", Value::F64(31.)).unwrap();
    assert_eq!(doc.evaluate(c, "out"), Ok(Value::F64(31.)));
    assert_eq!(doc.undo(), Ok(true));
    assert_eq!(doc.evaluate(c, "out"), Ok(Value::F64(12.)));
    let before = doc.write().unwrap();
    let version = doc.graph().version();
    let calls = doc.stats().calls;
    assert!(matches!(
        doc.edit(|e| {
            e.disconnect(b, "a")?;
            e.connect(c, "out", b, "a")
        }),
        Err(EditError::Graph(GraphError::Cycle { .. }))
    ));
    assert!(matches!(
        doc.edit(|e| {
            e.remove_node(a)?;
            e.connect(image, "out", b, "a")
        }),
        Err(EditError::Graph(GraphError::TypeMismatch { .. }))
    ));
    assert!(matches!(
        doc.edit(|e| {
            e.move_node(a, Position { x: 7., y: 0. })?;
            e.add_node("unknown.node", vec![], AT)
        }),
        Err(EditError::Graph(GraphError::Kind(NodeError::UnknownType(
            _
        ))))
    ));
    assert!(matches!(
        doc.edit(|e| {
            *e = Editor::new(e.registry());
            Ok(())
        }),
        Err(EditError::Editor(editor::EditError::ReplacedTransaction))
    ));
    assert_eq!(doc.write().unwrap(), before);
    assert_eq!(doc.graph().version(), version);
    assert_eq!((doc.undo_len(), doc.redo_len()), (1, 1));
    assert_eq!(doc.evaluate(c, "out"), Ok(Value::F64(12.)));
    assert_eq!(doc.stats().calls, calls);
    assert_eq!(doc.redo(), Ok(true));
    assert_eq!(doc.evaluate(c, "out"), Ok(Value::F64(31.)));
    doc.set_position(b, Position { x: 8., y: 10. }).unwrap();
    doc.edit(|e| e.remove_node(b)).unwrap();
    assert!(doc.evaluate(c, "out").is_err());
    doc.undo().unwrap();
    assert_eq!(doc.evaluate(c, "out"), Ok(Value::F64(31.)));
    doc.undo().unwrap();
    assert_eq!(doc.graph().node(b).unwrap().position, AT);
    doc.edit(|e| e.set_param(a, "value", Value::F64(5.)))
        .unwrap();
    assert_eq!(doc.redo(), Ok(false));
    assert_eq!(doc.evaluate(c, "out"), Ok(Value::F64(5.)));
}

#[test]
fn asset_exports_and_pending_redo_survive_invalid_wiring_and_reload() {
    let source = "schema=1\nkind=subgraph\nnodes\n1,math.negate,0,0,\nedges\nexports\ninput,1.a,in\noutput,1.out,out\n";
    let lib = Library(String::new());
    let mut doc = GraphDocument::open(source, &lib, &register_all).unwrap();
    doc.edit(|e| e.add_node("math.constant", vec![Value::F64(7.)], AT))
        .unwrap();
    assert_eq!(doc.undo(), Ok(true));
    assert!(matches!(
        doc.edit(|e| {
            let n = e.add_node("math.constant", vec![Value::F64(8.)], AT)?;
            e.connect(n, "out", NodeId(1), "a")
        }),
        Err(EditError::Asset(
            SubgraphError::ExportedInputConnected { .. }
        ))
    ));
    assert!(doc.reload("broken", &lib, &register_all).is_err());
    assert_eq!(doc.write().unwrap(), source);
    assert_eq!(doc.redo(), Ok(true));
    assert!(doc.write().unwrap().contains("value=7"));
    doc.reload(EMPTY, &lib, &register_all).unwrap();
    assert_eq!(doc.undo(), Ok(false));
    assert_eq!(doc.redo(), Ok(false));
}

#[test]
fn large_batch_retains_first_step_even_across_an_inner_undo() {
    let mut doc = blank();
    let id = doc
        .edit(|e| {
            let id = e.add_node("math.constant", vec![Value::F64(3.)], AT)?;
            for i in 0..=nodegraph::history::MAX_HISTORY {
                e.move_node(id, Position { x: i as f32, y: 0. })?;
            }
            assert!(e.undo()?);
            Ok(id)
        })
        .unwrap();
    let final_x = (nodegraph::history::MAX_HISTORY - 1) as f32;
    assert_eq!(doc.graph().node(id).unwrap().position.x, final_x);
    assert_eq!(doc.undo(), Ok(true));
    assert_eq!(doc.write().unwrap(), EMPTY);
    assert_eq!(doc.redo(), Ok(true));
    assert_eq!(doc.graph().node(id).unwrap().position.x, final_x);
    assert_eq!(doc.evaluate(id, "out"), Ok(Value::F64(3.)));
}
