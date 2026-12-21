//! IW4-I: non-image graph kinds host adapter (math graphs, unsupported families).

#[path = "../src/graph_kinds_host.rs"]
mod graph_kinds_host_under_test;

use graph_kinds_host_under_test::{
    GraphKindEntry, GraphKindsError, HostGraphKind, MATH_OUTPUT_PORT, MAX_BYTES, MAX_NODES,
    MathGraph, registry_listing,
};
use nodegraph::{
    graph::{Graph, NodeId, Position},
    value::Value,
};
use std::collections::BTreeMap;

const HEADER: &str = "schema=1\nkind=graph\nnodes\n";

#[test]
fn registry_lists_image_and_math_and_refuses_audio_and_geometry() {
    let listing = registry_listing();
    let kinds: Vec<_> = listing.iter().map(|entry| entry.kind).collect();
    assert_eq!(kinds, HostGraphKind::ALL.to_vec());

    let image = &listing[0];
    assert_eq!(
        image,
        &GraphKindEntry {
            kind: HostGraphKind::Image,
            supported: true,
            node_types: vec![
                "image.solid",
                "image.gradient",
                "image.invert",
                "image.add",
                "image.multiply",
                "image.threshold",
                "image.blur",
                "image.blend",
            ],
            message: None,
        }
    );
    let math = &listing[1];
    assert!(math.supported);
    assert_eq!(math.message, None);
    assert_eq!(
        math.node_types,
        vec![
            "math.constant",
            "math.add",
            "math.subtract",
            "math.multiply",
            "math.divide",
            "math.negate",
            "math.min",
            "math.max",
            "math.clamp",
        ]
    );

    for (entry, kind) in listing[2..]
        .iter()
        .zip([HostGraphKind::Audio, HostGraphKind::Geometry])
    {
        let expected =
            format!("{kind} graphs are not supported: nodegraph ships no {kind} node kinds yet");
        assert_eq!(entry.kind, kind);
        assert!(!entry.supported);
        assert!(!kind.is_supported());
        assert!(entry.node_types.is_empty());
        assert_eq!(entry.message.as_deref(), Some(expected.as_str()));
        assert_eq!(kind.node_types(), Err(GraphKindsError::Unsupported(kind)));
        let error = kind.registry().err().expect("unsupported registry");
        assert_eq!(error, GraphKindsError::Unsupported(kind));
        assert_eq!(error.to_string(), expected);
    }

    for kind in HostGraphKind::ALL {
        assert_eq!(HostGraphKind::parse(kind.name()), Ok(kind));
    }
    assert_eq!(
        HostGraphKind::parse("Math"),
        Err(GraphKindsError::UnknownFamily("Math".into()))
    );
    assert_eq!(
        HostGraphKind::of_type("math.add"),
        Some(HostGraphKind::Math)
    );
    assert_eq!(
        HostGraphKind::of_type("audio.osc"),
        Some(HostGraphKind::Audio)
    );
    assert_eq!(HostGraphKind::of_type("math."), None);
    assert_eq!(HostGraphKind::of_type("volume.fog"), None);

    let registry = HostGraphKind::Math.registry().expect("math registry");
    for name in HostGraphKind::Math.node_types().expect("math types") {
        assert!(registry.lookup(name).is_ok(), "{name}");
    }
    assert!(registry.lookup("image.solid").is_err());
    let registry = HostGraphKind::Image.registry().expect("image registry");
    assert!(registry.lookup("image.blend").is_ok());
    assert!(registry.lookup("math.add").is_err());
}

#[test]
fn unsupported_families_fail_closed_in_documents() {
    for (kind, family) in [("audio.oscillator", "audio"), ("geometry.cube", "geometry")] {
        let text = format!("{HEADER}0,{kind},0,0,\nedges\n");
        let error = MathGraph::open(&text).expect_err("unsupported family");
        assert_eq!(error, GraphKindsError::UnsupportedNode(kind.into()));
        assert!(
            error
                .to_string()
                .contains(&format!("nodegraph ships no {family} node kinds yet")),
            "{error}"
        );
        let mut doc = MathGraph::new().expect("new");
        assert_eq!(
            doc.add_node(kind, &[]),
            Err(GraphKindsError::UnsupportedNode(kind.into()))
        );
    }
}

fn exported_all_kinds() -> (MathGraph, BTreeMap<String, f64>) {
    let mut doc = MathGraph::new().expect("new math graph");
    let a = doc.add_node("math.constant", &[6.0]).expect("a");
    let b = doc.add_node("math.constant", &[3.0]).expect("b");
    let mut expected = BTreeMap::new();
    for (name, kind, value) in [
        ("add", "math.add", 9.0),
        ("subtract", "math.subtract", 3.0),
        ("multiply", "math.multiply", 18.0),
        ("divide", "math.divide", 2.0),
        ("min", "math.min", 3.0),
        ("max", "math.max", 6.0),
    ] {
        let node = doc.add_node(kind, &[]).expect(kind);
        doc.connect(a, node, "a").expect("connect a");
        doc.connect(b, node, "b").expect("connect b");
        doc.export_output(name, node).expect("export");
        expected.insert(name.to_owned(), value);
    }
    let negate = doc.add_node("math.negate", &[]).expect("negate");
    doc.connect(a, negate, "a").expect("connect negate");
    doc.export_output("negate", negate).expect("export negate");
    expected.insert("negate".into(), -6.0);
    let clamp = doc.add_node("math.clamp", &[0.0, 4.0]).expect("clamp");
    doc.connect(a, clamp, "x").expect("connect clamp");
    doc.export_output("clamp", clamp).expect("export clamp");
    expected.insert("clamp".into(), 4.0);
    doc.export_output("constant", b).expect("export constant");
    expected.insert("constant".into(), 3.0);
    (doc, expected)
}

#[test]
fn builds_and_evaluates_all_nine_math_kinds_exactly() {
    let (doc, expected) = exported_all_kinds();
    assert_eq!(doc.node_count(), 10);
    let mut used: Vec<_> = doc
        .graph()
        .nodes()
        .map(|(_, node)| node.type_name.clone())
        .collect();
    used.sort();
    used.dedup();
    let mut all: Vec<_> = HostGraphKind::Math
        .node_types()
        .expect("types")
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    all.sort();
    assert_eq!(used, all);

    doc.validate().expect("valid");
    assert_eq!(doc.evaluate().expect("evaluate"), expected);
    let narrow: BTreeMap<String, f32> = expected
        .iter()
        .map(|(name, value)| (name.clone(), *value as f32))
        .collect();
    assert_eq!(doc.evaluate_f32().expect("evaluate f32"), narrow);
    assert_eq!(doc.evaluate_node(NodeId(0)), Ok(6.0));
    assert_eq!(MATH_OUTPUT_PORT, "out");
}

#[test]
fn parses_and_evaluates_canonical_text_with_sink_outputs() {
    // ((2.5 + 0.5) * -(4)) clamped to [-10, 10] -> -10; min(2.5, 4) / 0.5 -> 5.
    let text = format!(
        "{HEADER}\
0,math.constant,0,0,value=2.5\n\
1,math.constant,212,0,value=0.5\n\
2,math.constant,424,0,value=4\n\
3,math.add,636,0,\n\
4,math.negate,0,112,\n\
5,math.multiply,212,112,\n\
6,math.clamp,424,112,lo=-10;hi=10\n\
7,math.min,636,112,\n\
8,math.divide,0,224,\n\
9,math.subtract,212,224,\n\
10,math.max,424,224,\n\
edges\n\
0.out,3.a\n\
0.out,7.a\n\
0.out,9.a\n\
1.out,3.b\n\
1.out,8.b\n\
1.out,9.b\n\
2.out,4.a\n\
2.out,7.b\n\
3.out,5.a\n\
4.out,5.b\n\
5.out,6.x\n\
6.out,10.b\n\
7.out,8.a\n\
9.out,10.a\n"
    );
    let doc = MathGraph::open(&text).expect("open canonical math text");
    let outputs = doc.evaluate().expect("evaluate");
    // Sinks: 8 = min(2.5,4)/0.5 = 5; 10 = max(2.5-0.5, clamp(3*-4)) = 2.
    let expected = BTreeMap::from([("10".to_owned(), 2.0), ("8".to_owned(), 5.0)]);
    assert_eq!(outputs, expected);
    assert_eq!(doc.evaluate_node(NodeId(6)), Ok(-10.0));
    assert_eq!(doc.evaluate_node(NodeId(5)), Ok(-12.0));
    assert_eq!(doc.to_text().expect("write"), text);
}

#[test]
fn round_trips_through_bsg_text() {
    let (doc, expected) = exported_all_kinds();
    let text = doc.to_text().expect("write");
    assert!(
        text.starts_with("schema=1\nkind=subgraph\nnodes\n"),
        "{text}"
    );
    assert!(text.len() <= MAX_BYTES);
    let reopened = MathGraph::open(&text).expect("reopen");
    assert_eq!(reopened.graph(), doc.graph());
    assert_eq!(reopened.to_text().expect("rewrite"), text);
    assert_eq!(reopened.evaluate().expect("evaluate"), expected);

    // Non-trivial f64 values survive the text round trip bit-for-bit.
    let mut doc = MathGraph::new().expect("new");
    let a = doc.add_node("math.constant", &[0.1]).expect("a");
    let b = doc.add_node("math.constant", &[0.2]).expect("b");
    let sum = doc.add_node("math.add", &[]).expect("sum");
    doc.connect(a, sum, "a").expect("a");
    doc.connect(b, sum, "b").expect("b");
    doc.set_param(b, "value", -1.0e-300).expect("set");
    let text = doc.to_text().expect("write");
    let reopened = MathGraph::open(&text).expect("reopen");
    assert_eq!(reopened.graph(), doc.graph());
    let value = reopened.evaluate().expect("evaluate")["2"];
    assert_eq!(value.to_bits(), (0.1f64 + -1.0e-300).to_bits());

    // An in-memory graph built directly with nodegraph is adopted the same way.
    let registry = HostGraphKind::Math.registry().expect("registry");
    let mut graph = Graph::new();
    let c = graph
        .add_node(
            &registry,
            "math.constant",
            vec![Value::F64(7.0)],
            Position { x: 0.0, y: 0.0 },
        )
        .expect("constant");
    let n = graph
        .add_node(
            &registry,
            "math.negate",
            vec![],
            Position { x: 1.0, y: 0.0 },
        )
        .expect("negate");
    graph.connect(c, "out", n, "a").expect("connect");
    let adopted = MathGraph::from_graph(graph).expect("adopt");
    assert_eq!(
        adopted.evaluate().expect("evaluate"),
        BTreeMap::from([(n.0.to_string(), -7.0)])
    );
}

#[test]
fn rejects_more_than_sixty_four_nodes() {
    let mut doc = MathGraph::new().expect("new");
    for i in 0..MAX_NODES {
        doc.add_node("math.constant", &[i as f64])
            .expect("within limit");
    }
    assert_eq!(doc.node_count(), 64);
    assert_eq!(
        doc.add_node("math.constant", &[0.0]),
        Err(GraphKindsError::TooManyNodes)
    );
    let text = doc.to_text().expect("64 nodes fit");
    assert_eq!(MathGraph::open(&text).expect("open 64").node_count(), 64);

    let mut over = String::from(HEADER);
    for i in 0..=MAX_NODES {
        over.push_str(&format!("{i},math.constant,{i},0,value=1\n"));
    }
    over.push_str("edges\n");
    assert!(over.len() <= MAX_BYTES);
    let error = MathGraph::open(&over).expect_err("65 nodes");
    assert_eq!(error, GraphKindsError::TooManyNodes);
    assert_eq!(error.to_string(), "graph limit is 64 nodes");

    let high_id = format!("{HEADER}64,math.constant,0,0,value=1\nedges\n");
    assert_eq!(
        MathGraph::open(&high_id).map(|_| ()),
        Err(GraphKindsError::NodeIdOutOfRange(64))
    );

    let registry = HostGraphKind::Math.registry().expect("registry");
    let mut graph = Graph::new();
    for _ in 0..=MAX_NODES {
        graph
            .add_node(
                &registry,
                "math.constant",
                vec![Value::F64(1.0)],
                Position { x: 0.0, y: 0.0 },
            )
            .expect("raw add");
    }
    assert_eq!(
        MathGraph::from_graph(graph).map(|_| ()),
        Err(GraphKindsError::TooManyNodes)
    );
}

#[test]
fn rejects_documents_over_sixteen_kib() {
    let mut text = format!("{HEADER}0,math.constant,0,0,value=1\nedges\n");
    let pad = MAX_BYTES + 1 - text.len();
    text.push_str(&"#".repeat(pad));
    assert_eq!(text.len(), MAX_BYTES + 1);
    let error = MathGraph::open(&text).expect_err("oversized");
    assert_eq!(
        error,
        GraphKindsError::TooLarge {
            bytes: MAX_BYTES + 1
        }
    );
    assert!(error.to_string().contains("16 KiB"), "{error}");

    // A valid graph text of exactly 16 KiB passes the size gate (and fails later
    // only on the stray padding, not the bound).
    let mut exact = format!("{HEADER}0,math.constant,0,0,value=1\nedges\n");
    exact.push_str(&"#".repeat(MAX_BYTES - exact.len()));
    assert!(!matches!(
        MathGraph::open(&exact),
        Err(GraphKindsError::TooLarge { .. })
    ));
}

#[test]
fn rejects_unknown_mixed_linked_and_malformed_kinds() {
    let open = |kind: &str| MathGraph::open(&format!("{HEADER}0,{kind},0,0,\nedges\n")).map(|_| ());
    assert_eq!(
        open("math.pow"),
        Err(GraphKindsError::UnknownKind("math.pow".into()))
    );
    assert_eq!(
        open("custom.node"),
        Err(GraphKindsError::UnknownKind("custom.node".into()))
    );
    assert_eq!(
        open("image.bogus"),
        Err(GraphKindsError::UnknownKind("image.bogus".into()))
    );
    let mixed = open("image.invert").expect_err("mixed");
    assert_eq!(
        mixed,
        GraphKindsError::MixedKinds {
            expected: HostGraphKind::Math,
            found: "image.invert".into(),
        }
    );
    assert!(mixed.to_string().contains("mixed graph kinds"), "{mixed}");
    assert_eq!(
        open("asset/group.bsg"),
        Err(GraphKindsError::LinkedAsset("asset/group.bsg".into()))
    );

    let mut doc = MathGraph::new().expect("new");
    assert_eq!(
        doc.add_node("math.pow", &[]),
        Err(GraphKindsError::UnknownKind("math.pow".into()))
    );
    assert_eq!(
        doc.add_node("image.solid", &[]),
        Err(GraphKindsError::MixedKinds {
            expected: HostGraphKind::Math,
            found: "image.solid".into(),
        })
    );

    assert!(matches!(
        MathGraph::open("schema=2\nkind=graph\nnodes\nedges\n"),
        Err(GraphKindsError::Malformed(_))
    ));
    assert!(matches!(
        MathGraph::open(&format!("{HEADER}0,math.constant,0,0,value=1\n")),
        Err(GraphKindsError::Malformed(_))
    ));
    assert!(matches!(
        MathGraph::open(&format!("{HEADER}0,math.constant,0,0,value=1\nedges")),
        Err(GraphKindsError::Format(_))
    ));
}

#[test]
fn rejects_cycles_unwired_inputs_and_bad_evaluations() {
    let cycle =
        format!("{HEADER}0,math.negate,0,0,\n1,math.negate,212,0,\nedges\n0.out,1.a\n1.out,0.a\n");
    let error = MathGraph::open(&cycle).map(|_| ()).expect_err("cycle");
    assert_eq!(
        error,
        GraphKindsError::Cycle {
            from: NodeId(1),
            to: NodeId(0),
        }
    );
    assert!(error.to_string().contains("cycle"), "{error}");

    let mut doc = MathGraph::new().expect("new");
    let a = doc.add_node("math.negate", &[]).expect("a");
    let b = doc.add_node("math.negate", &[]).expect("b");
    doc.connect(a, b, "a").expect("a -> b");
    assert!(matches!(
        doc.connect(b, a, "a"),
        Err(GraphKindsError::Cycle { .. })
    ));
    assert_eq!(
        doc.evaluate(),
        Err(GraphKindsError::UnconnectedInput {
            node: a,
            port: "a".into(),
        })
    );
    let unwired = format!("{HEADER}0,math.add,0,0,\nedges\n");
    assert!(matches!(
        MathGraph::open(&unwired),
        Err(GraphKindsError::UnconnectedInput { .. })
    ));
    assert_eq!(
        MathGraph::open(&format!("{HEADER}edges\n")).map(|_| ()),
        Err(GraphKindsError::Empty)
    );

    let mut doc = MathGraph::new().expect("new");
    let num = doc.add_node("math.constant", &[1.0]).expect("num");
    let zero = doc.add_node("math.constant", &[0.0]).expect("zero");
    let div = doc.add_node("math.divide", &[]).expect("div");
    doc.connect(num, div, "a").expect("a");
    doc.connect(zero, div, "b").expect("b");
    assert!(matches!(doc.evaluate(), Err(GraphKindsError::Eval(_))));
    doc.set_param(zero, "value", 4.0).expect("set");
    assert_eq!(doc.evaluate(), Ok(BTreeMap::from([("2".to_owned(), 0.25)])));
    assert!(matches!(
        doc.set_param(zero, "value", f64::NAN),
        Err(GraphKindsError::Graph(_))
    ));

    let mut doc = MathGraph::new().expect("new");
    let x = doc.add_node("math.constant", &[5.0]).expect("x");
    let clamp = doc.add_node("math.clamp", &[2.0, 1.0]).expect("clamp");
    doc.connect(x, clamp, "x").expect("x");
    assert!(matches!(doc.evaluate(), Err(GraphKindsError::Eval(_))));

    let mut doc = MathGraph::new().expect("new");
    doc.add_node("math.constant", &[1.0e300]).expect("big");
    assert_eq!(
        doc.evaluate(),
        Ok(BTreeMap::from([("0".to_owned(), 1.0e300)]))
    );
    assert_eq!(
        doc.evaluate_f32(),
        Err(GraphKindsError::F32Range {
            name: "0".into(),
            value: 1.0e300,
        })
    );
}
