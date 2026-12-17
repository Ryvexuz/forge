use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use color::ColorPipelineSpec;
use color::ocio::{OcioViewConfig, ViewTransform, WorkingSpace};
use color::ocio_lut::{LutDomain, bake_aces_srgb_lut3d};
use compositor::{
    BezierVertex, BridgeError, COMP_APPLY_MASK, COMP_COLOR_GRADE, COMP_GAUSSIAN_BLUR, COMP_LUT3D,
    COMP_ROTO_MASK, COMP_SOURCE, COMP_TRANSFORM_OVER, ChromaKeyParams, ColorWheelsGrade, CompGraph,
    CompOp, Homography, ImageRgba, Lut3DInterpolation, Lut3DSource, MAX_BRIDGE_GRAPH_PIXELS,
    MAX_BRIDGE_NODES, MAX_CONTOUR_VERTICES, MAX_MASK_DIM, MAX_SOURCE_DIM, MaskMode, MergeMode,
    RotoContour, RotoMask, comp_graph_to_document, comp_graph_to_nodegraph, comp_graph_to_text,
    document_to_comp_graph, eval_document_image, nodegraph_to_comp_graph,
    nodegraph_to_comp_graph_with_sources, open_compositor_document,
    open_compositor_document_with_sources, register_compositor_kinds,
};
use nodegraph::document::{EditError, GraphDocument};
use nodegraph::eval::EvalError;
use nodegraph::graph::{
    Graph as NgGraph, GraphError as NgGraphError, NodeId as NgNodeId, Position,
};
use nodegraph::kind::KindRegistry;
use nodegraph::subgraph::{AssetSource, SubgraphError};
use nodegraph::value::{Value, ValueType};

fn make_gradient_hdr(w: usize, h: usize) -> ImageRgba {
    let mut pixels = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / (w.saturating_sub(1).max(1)) as f32;
            let fy = y as f32 / (h.saturating_sub(1).max(1)) as f32;
            if (x + y) % 5 == 0 {
                // Green-screen sample
                pixels.push([0.05, 0.85, 0.12, 1.0]);
            } else {
                // HDR values > 1.0 + sub-unit values
                pixels.push([0.15 + 1.8 * fx, 0.1 + 0.9 * fy, 0.2 + 0.6 * (1.0 - fx), 1.0]);
            }
        }
    }
    ImageRgba::from_pixels(w, h, 4096, pixels).unwrap()
}

fn assert_images_bit_exact(a: &ImageRgba, b: &ImageRgba, ctx: &str) {
    assert_eq!(
        (a.width, a.height),
        (b.width, b.height),
        "{ctx}: dims mismatch"
    );
    assert_eq!(a.pixels.len(), b.pixels.len(), "{ctx}: len mismatch");
    for (i, (pa, pb)) in a.pixels.iter().zip(b.pixels.iter()).enumerate() {
        for c in 0..4 {
            assert_eq!(
                pa[c].to_bits(),
                pb[c].to_bits(),
                "{ctx}: pixel {i} ch {c} mismatch: {} vs {}",
                pa[c],
                pb[c]
            );
        }
    }
}

#[test]
fn lossless_comp_graph_nodegraph_document_save_reopen_parity_all_ops() {
    let (w, h) = (16, 12);
    let bg = ImageRgba::filled(w, h, 4096, [0.15, 0.25, 0.45, 1.0]).unwrap();
    let fg = make_gradient_hdr(w, h);

    let cube_txt = "\
LUT_3D_SIZE 2
DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0
0.0 0.0 0.0
0.0 0.0 1.0
0.0 1.0 0.0
0.0 1.0 1.0
1.0 0.0 0.0
1.0 0.0 1.0
1.0 1.0 0.0
1.0 1.0 1.0
";
    let cube_lut = Lut3DSource::from_cube_str(cube_txt).unwrap();
    let baked_lut =
        bake_aces_srgb_lut3d(5, WorkingSpace::LinearSrgb, LutDomain::aces_hdr_default())
            .expect("bake small ACES 3D LUT");

    let mut comp = CompGraph::new(64);
    let bg_id = comp.add_node(CompOp::Source(bg)).unwrap();
    let fg_id = comp.add_node(CompOp::Source(fg)).unwrap();
    let key_id = comp
        .add_node(CompOp::ChromaKey {
            input: fg_id,
            params: ChromaKeyParams::default(),
        })
        .unwrap();
    let grade_id = comp
        .add_node(CompOp::ColorGrade {
            input: key_id,
            grade: ColorWheelsGrade {
                lift: [0.01, -0.02, 0.005],
                gamma: [1.05, 1.0, 0.95],
                gain: [1.1, 0.98, 0.92],
                saturation: 1.12,
                exposure_stops: 0.15,
            },
        })
        .unwrap();
    let warp_h = Homography::from_quad_correspondences(
        [[2.0, 2.0], [13.0, 2.0], [13.0, 9.0], [2.0, 9.0]],
        [[2.5, 1.8], [13.3, 2.3], [12.8, 9.2], [2.2, 8.7]],
    )
    .unwrap();
    let warp_id = comp
        .add_node(CompOp::PlanarWarp {
            input: grade_id,
            homography: warp_h,
        })
        .unwrap();
    let blur_id = comp
        .add_node(CompOp::GaussianBlur {
            input: warp_id,
            sigma_x: 0.75,
            sigma_y: 0.5,
        })
        .unwrap();
    let roto_mask = RotoMask::new(RotoContour::circle_bezier(8.0, 6.0, 4.5))
        .with_feather(2.5)
        .with_opacity(0.9)
        .with_homography(warp_h);
    let roto_id = comp
        .add_node(CompOp::RotoMask {
            width: w,
            height: h,
            mask: roto_mask.clone(),
        })
        .unwrap();
    let poly_roto_id = comp
        .add_node(CompOp::RotoMask {
            width: w,
            height: h,
            mask: RotoMask::new(RotoContour::rectangle(1.0, 1.0, 12.0, 9.0)).with_invert(true),
        })
        .unwrap();
    let masked_id = comp
        .add_node(CompOp::ApplyMask {
            input: blur_id,
            mask: roto_id,
            mode: MaskMode::Multiply,
            invert: false,
            mix: 0.85,
        })
        .unwrap();
    let over_id = comp
        .add_node(CompOp::TransformOver {
            bg: bg_id,
            fg: masked_id,
            dx: 0.5,
            dy: -0.25,
        })
        .unwrap();
    let merge_id = comp
        .add_node(CompOp::Merge {
            bg: over_id,
            fg: poly_roto_id,
            mode: MergeMode::Screen,
            mix: 0.2,
        })
        .unwrap();
    let lut_cube_id = comp
        .add_node(CompOp::Lut3D {
            input: merge_id,
            lut: cube_lut,
            interpolation: Lut3DInterpolation::Trilinear,
        })
        .unwrap();
    let lut_baked_id = comp
        .add_node(CompOp::Lut3D {
            input: lut_cube_id,
            lut: Lut3DSource::Baked(baked_lut),
            interpolation: Lut3DInterpolation::Tetrahedral,
        })
        .unwrap();
    let rust_ocio_id = comp
        .add_node(CompOp::OcioTransform {
            input: lut_baked_id,
            spec: ColorPipelineSpec::rust_view(OcioViewConfig {
                config_id: "bridge-rust-view".to_string(),
                working_space: WorkingSpace::LinearSrgb,
                view: ViewTransform::KhronosPbrNeutral,
                exposure_stops: 0.1,
                look_lut: None,
            }),
        })
        .unwrap();
    let native_ocio_id = comp
        .add_node(CompOp::OcioTransform {
            input: merge_id,
            spec: ColorPipelineSpec::ocio_aces_srgb_display(WorkingSpace::LinearSrgb),
        })
        .unwrap();

    // 1. Export CompGraph -> GraphDocument -> canonical .bsg text -> reopen.
    let doc = comp_graph_to_document(&comp).expect("comp_graph_to_document");
    assert_eq!(doc.graph().node_count(), comp.node_count());
    for (id, _) in comp.nodes() {
        assert!(
            doc.graph().node(NgNodeId(id)).is_some(),
            "node ID {id} must be preserved in GraphDocument"
        );
    }

    let saved_text = doc.write().expect("canonical .bsg write");
    assert_eq!(saved_text, comp_graph_to_text(&comp).unwrap());
    let mut reopened = open_compositor_document(&saved_text).expect("reopen .bsg document");
    assert_eq!(
        reopened.write().unwrap(),
        saved_text,
        "save/reopen canonical text must be identical"
    );

    // 2. Reconstruct CompGraph from reopened GraphDocument and verify exact structural & op equality.
    let mut roundtripped = document_to_comp_graph(&reopened, 64).expect("document_to_comp_graph");
    assert_eq!(roundtripped.node_count(), comp.node_count());
    for (id, orig_op) in comp.nodes() {
        let rt_op = roundtripped
            .node(id)
            .unwrap_or_else(|| panic!("missing node id {id} after round-trip"));
        assert_eq!(rt_op, orig_op, "CompOp mismatch at node {id}");
    }

    // 3. Bit-exact evaluation parity across CompGraph, round-tripped CompGraph, and GraphDocument::evaluate!
    for &root in &[rust_ocio_id, native_ocio_id, masked_id, roto_id] {
        let orig_img = comp.eval(root).unwrap();
        let rt_img = roundtripped.eval(root).unwrap();
        let doc_img = eval_document_image(&mut reopened, root).unwrap();
        assert_images_bit_exact(&orig_img, &rt_img, "comp vs roundtripped comp");
        assert_images_bit_exact(&orig_img, &doc_img, "comp vs GraphDocument::evaluate");
    }

    // 4. Verify RotoMask secondary typed `area` (F64) socket matches RotoMask::matte_area.
    let expected_area = roto_mask.matte_area(w, h).unwrap();
    match reopened.evaluate(NgNodeId(roto_id), "area").unwrap() {
        Value::F64(a) => assert!((a - expected_area).abs() < 1e-9),
        other => panic!("expected F64 area output, got {other:?}"),
    }
}

#[test]
fn dirty_node_recomputation_and_undo_redo_in_graph_document() {
    let (w, h) = (24, 24);
    let bg = ImageRgba::filled(w, h, 4096, [0.1, 0.2, 0.35, 1.0]).unwrap();
    let fg = make_gradient_hdr(w, h);

    let mut comp = CompGraph::new(32);
    let bg_id = comp.add_node(CompOp::Source(bg)).unwrap();
    let fg_id = comp.add_node(CompOp::Source(fg)).unwrap();
    let key_id = comp
        .add_node(CompOp::ChromaKey {
            input: fg_id,
            params: ChromaKeyParams::default(),
        })
        .unwrap();
    let grade_id = comp
        .add_node(CompOp::ColorGrade {
            input: key_id,
            grade: ColorWheelsGrade::default(),
        })
        .unwrap();
    let roto_id = comp
        .add_node(CompOp::RotoMask {
            width: w,
            height: h,
            mask: RotoMask::new(RotoContour::circle_bezier(12.0, 12.0, 8.0)).with_feather(2.0),
        })
        .unwrap();
    let mask_id = comp
        .add_node(CompOp::ApplyMask {
            input: grade_id,
            mask: roto_id,
            mode: MaskMode::Multiply,
            invert: false,
            mix: 1.0,
        })
        .unwrap();
    let merge_id = comp
        .add_node(CompOp::Merge {
            bg: bg_id,
            fg: mask_id,
            mode: MergeMode::Over,
            mix: 1.0,
        })
        .unwrap();

    let mut doc = comp_graph_to_document(&comp).unwrap();

    // Initial evaluation runs all 7 nodes once.
    let img0 = eval_document_image(&mut doc, merge_id).unwrap();
    assert_eq!(doc.stats().calls, 7);
    assert!(doc.dirty_nodes().is_empty());

    // Second evaluation hits cache completely (0 additional calls).
    let img0_cached = eval_document_image(&mut doc, merge_id).unwrap();
    assert_images_bit_exact(&img0, &img0_cached, "cached eval");
    assert_eq!(doc.stats().calls, 7);

    // Edit ColorGrade exposure: ONLY {grade_id, mask_id, merge_id} become dirty!
    doc.set_param(NgNodeId(grade_id), "exposure_stops", Value::F64(0.8))
        .unwrap();
    let expected_dirty: BTreeSet<NgNodeId> = [grade_id, mask_id, merge_id]
        .into_iter()
        .map(NgNodeId)
        .collect();
    assert_eq!(
        doc.dirty_nodes(),
        expected_dirty,
        "only downstream cone of ColorGrade must be marked dirty"
    );

    let img1 = eval_document_image(&mut doc, merge_id).unwrap();
    assert_eq!(
        doc.stats().calls,
        10,
        "only the 3 dirty nodes should have been recomputed"
    );
    assert_ne!(img1, img0);
    // Parity with reconstructed CompGraph after live document edit.
    let mut comp_after_edit = document_to_comp_graph(&doc, 32).unwrap();
    assert_images_bit_exact(
        &img1,
        &comp_after_edit.eval(merge_id).unwrap(),
        "edited parity",
    );

    // Edit RotoMask feather: ONLY {roto_id, mask_id, merge_id} become dirty!
    doc.set_param(NgNodeId(roto_id), "feather", Value::F64(6.0))
        .unwrap();
    let expected_roto_dirty: BTreeSet<NgNodeId> = [roto_id, mask_id, merge_id]
        .into_iter()
        .map(NgNodeId)
        .collect();
    assert_eq!(doc.dirty_nodes(), expected_roto_dirty);
    let img2 = eval_document_image(&mut doc, merge_id).unwrap();
    assert_eq!(doc.stats().calls, 13);
    assert_ne!(img2, img1);

    // Undo twice restores exact initial frame.
    assert!(doc.undo().unwrap());
    assert!(doc.undo().unwrap());
    let img_undone = eval_document_image(&mut doc, merge_id).unwrap();
    assert_images_bit_exact(&img_undone, &img0, "undo restores original output");
}

#[test]
fn rejects_cycles_type_mismatches_bad_sockets_missing_inputs_and_invalid_params() {
    let mut reg = KindRegistry::new();
    register_compositor_kinds(&mut reg).unwrap();

    // 1. Socket type mismatch: connecting F64 `area` output of `comp.roto_mask` to Image input fails.
    let mut comp = CompGraph::new(16);
    let src_id = comp
        .add_node(CompOp::Source(
            ImageRgba::filled(8, 8, 64, [0.5, 0.5, 0.5, 1.0]).unwrap(),
        ))
        .unwrap();
    let roto_id = comp
        .add_node(CompOp::RotoMask {
            width: 8,
            height: 8,
            mask: RotoMask::new(RotoContour::rectangle(1.0, 1.0, 5.0, 5.0)),
        })
        .unwrap();
    let grade_id = comp
        .add_node(CompOp::ColorGrade {
            input: src_id,
            grade: ColorWheelsGrade::default(),
        })
        .unwrap();

    let mut ng = comp_graph_to_nodegraph(&comp).unwrap();
    // Disconnect grade.in, then try to connect F64 roto.area -> Image grade.in.
    ng.disconnect(NgNodeId(grade_id), "in").unwrap();
    assert_eq!(
        ng.connect(NgNodeId(roto_id), "area", NgNodeId(grade_id), "in"),
        Err(NgGraphError::TypeMismatch {
            from: ValueType::F64,
            to: ValueType::Image,
        })
    );

    // 2. Bad / unknown socket name rejection.
    assert!(matches!(
        ng.connect(
            NgNodeId(roto_id),
            "nonexistent_out",
            NgNodeId(grade_id),
            "in"
        ),
        Err(NgGraphError::UnknownPort { .. })
    ));
    assert!(matches!(
        ng.connect(NgNodeId(src_id), "out", NgNodeId(grade_id), "bogus_in"),
        Err(NgGraphError::UnknownPort { .. })
    ));

    // 3. Missing required input socket rejected by nodegraph_to_comp_graph AND eval.
    assert_eq!(
        nodegraph_to_comp_graph(&ng, 16).err(),
        Some(BridgeError::MissingInput {
            node: grade_id,
            port: "in".into(),
        })
    );
    let mut doc_unconnected =
        open_compositor_document(&nodegraph::format::write(&ng).unwrap()).unwrap();
    assert!(matches!(
        eval_document_image(&mut doc_unconnected, grade_id),
        Err(BridgeError::Eval(EvalError::UnconnectedInput { .. }))
    ));

    // 4. Cycle rejection in live GraphDocument::edit and in .bsg text parsing.
    let mut doc = comp_graph_to_document(&comp).unwrap();
    let cycle_err = doc.edit(|ed| {
        let g2 = ed.add_node(
            COMP_COLOR_GRADE,
            vec![
                Value::F64(0.0),
                Value::F64(0.0),
                Value::F64(0.0),
                Value::F64(1.0),
                Value::F64(1.0),
                Value::F64(1.0),
                Value::F64(1.0),
                Value::F64(1.0),
                Value::F64(1.0),
                Value::F64(1.0),
                Value::F64(0.0),
            ],
            Position { x: 400.0, y: 0.0 },
        )?;
        ed.connect(NgNodeId(grade_id), "out", g2, "in")?;
        ed.disconnect(NgNodeId(grade_id), "in")?;
        // Attempt to close cycle g2 -> grade_id.
        ed.connect(g2, "out", NgNodeId(grade_id), "in")?;
        Ok(())
    });
    assert!(
        matches!(cycle_err, Err(EditError::Graph(NgGraphError::Cycle { .. }))),
        "live edit cycle must be rejected, got {cycle_err:?}"
    );

    // Cycle in raw .bsg text must be rejected on open_compositor_document.
    let cyclic_bsg = "\
schema=1
kind=graph
nodes
1,comp.gaussian_blur,0,0,sigma_x=1;sigma_y=1
2,comp.gaussian_blur,240,0,sigma_x=1;sigma_y=1
edges
1.out,2.in
2.out,1.in
";
    assert!(
        open_compositor_document(cyclic_bsg).is_err(),
        "cyclic .bsg graph text must be rejected"
    );

    // 5. Unknown node kind rejected by nodegraph_to_comp_graph.
    let mut mixed_reg = KindRegistry::new();
    register_compositor_kinds(&mut mixed_reg).unwrap();
    nodegraph::kinds::math::register(&mut mixed_reg).unwrap();
    let mut foreign_ng = NgGraph::new();
    foreign_ng
        .add_node(
            &mixed_reg,
            "math.constant",
            vec![Value::F64(42.0)],
            Position { x: 0.0, y: 0.0 },
        )
        .unwrap();
    assert_eq!(
        nodegraph_to_comp_graph(&foreign_ng, 16).err(),
        Some(BridgeError::UnknownNodeKind("math.constant".into()))
    );

    // 6. Node limit enforcement.
    assert_eq!(
        document_to_comp_graph(&doc, 2).err(),
        Some(BridgeError::NodeLimitExceeded)
    );

    // 7. Invalid parameters: one isolated fault per document, asserting the exact `BadParam`.
    let valid_contour = {
        let mut g = CompGraph::new(4);
        let id = g
            .add_node(CompOp::RotoMask {
                width: 4,
                height: 4,
                mask: RotoMask::new(RotoContour::rectangle(0.0, 0.0, 3.0, 3.0)),
            })
            .unwrap();
        let ng = comp_graph_to_nodegraph(&g).unwrap();
        match &ng.node(NgNodeId(id)).unwrap().params[2].1 {
            Value::Text(s) => s.clone(),
            other => panic!("expected text contour, got {other:?}"),
        }
    };

    // 7a. Corrupt contour base64 alone -> BadParam { node: 2, param: "contour" }.
    let bad_contour_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=4;height=4;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n2,{COMP_ROTO_MASK},0,140,width=4;height=4;contour=NOT_VALID_CONTOUR;feather=0;invert=false;opacity=1;h00=1;h01=0;h02=0;h10=0;h11=1;h12=0;h20=0;h21=0;h22=1\n3,{COMP_APPLY_MASK},240,0,mode=multiply;invert=false;mix=1\nedges\n1.out,3.in\n2.out,3.mask\n"
    );
    let mut bad_contour_doc = open_compositor_document(&bad_contour_bsg).unwrap();
    assert!(
        matches!(
            document_to_comp_graph(&bad_contour_doc, 16),
            Err(BridgeError::BadParam { node: 2, ref param, .. }) if param == "contour"
        ),
        "expected BadParam on node 2 contour"
    );
    assert!(eval_document_image(&mut bad_contour_doc, 3).is_err());

    // 7b. Unknown mask mode alone -> BadParam { node: 3, param: "mode" }.
    let bad_mode_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=4;height=4;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n2,{COMP_ROTO_MASK},0,140,width=4;height=4;contour={valid_contour};feather=0;invert=false;opacity=1;h00=1;h01=0;h02=0;h10=0;h11=1;h12=0;h20=0;h21=0;h22=1\n3,{COMP_APPLY_MASK},240,0,mode=bogus;invert=false;mix=1\nedges\n1.out,3.in\n2.out,3.mask\n"
    );
    let mut bad_mode_doc = open_compositor_document(&bad_mode_bsg).unwrap();
    assert!(
        matches!(
            document_to_comp_graph(&bad_mode_doc, 16),
            Err(BridgeError::BadParam { node: 3, ref param, .. }) if param == "mode"
        ),
        "expected BadParam on node 3 mode"
    );
    assert!(eval_document_image(&mut bad_mode_doc, 3).is_err());

    // 7c. Out-of-range mix=2.5 alone -> BadParam { node: 3, param: "mix" }.
    let bad_mix_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=4;height=4;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n2,{COMP_ROTO_MASK},0,140,width=4;height=4;contour={valid_contour};feather=0;invert=false;opacity=1;h00=1;h01=0;h02=0;h10=0;h11=1;h12=0;h20=0;h21=0;h22=1\n3,{COMP_APPLY_MASK},240,0,mode=multiply;invert=false;mix=2.5\nedges\n1.out,3.in\n2.out,3.mask\n"
    );
    let mut bad_mix_doc = open_compositor_document(&bad_mix_bsg).unwrap();
    assert!(
        matches!(
            document_to_comp_graph(&bad_mix_doc, 16),
            Err(BridgeError::BadParam { node: 3, ref param, .. }) if param == "mix"
        ),
        "expected BadParam on node 3 mix"
    );
    assert!(eval_document_image(&mut bad_mix_doc, 3).is_err());
}

#[test]
fn external_source_library_ref_roundtrip() {
    let img = make_gradient_hdr(8, 8);
    let mut sources = BTreeMap::new();
    sources.insert("plate_001".to_string(), img.clone());
    let lib = Arc::new(sources);

    let bsg = "\
schema=1
kind=graph
nodes
1,comp.source,0,0,width=8;height=8;encoding=ref;data=plate_001
2,comp.gaussian_blur,240,0,sigma_x=1;sigma_y=1
edges
1.out,2.in
";
    // Opening without library fails cleanly when evaluating or converting to CompGraph.
    let mut doc_no_lib = open_compositor_document(bsg).unwrap();
    assert!(eval_document_image(&mut doc_no_lib, 2).is_err());
    assert!(document_to_comp_graph(&doc_no_lib, 16).is_err());

    // Opening with library evaluates and converts to CompGraph with bit-exact parity.
    let mut doc = open_compositor_document_with_sources(bsg, Arc::clone(&lib)).unwrap();
    let doc_out = eval_document_image(&mut doc, 2).unwrap();
    let mut comp =
        nodegraph_to_comp_graph_with_sources(doc.graph(), 16, Some(lib.as_ref())).unwrap();
    let comp_out = comp.eval(2).unwrap();
    assert_images_bit_exact(&doc_out, &comp_out, "ref source library parity");
}

struct TestNoAssets;
impl AssetSource for TestNoAssets {
    fn read(&self, path: &str) -> Result<String, SubgraphError> {
        Err(SubgraphError::MissingAsset { path: path.into() })
    }
}

fn b64u_encode_test(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let (chunks, rem) = bytes.as_chunks::<3>();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        }
        _ => {}
    }
    out
}

#[test]
fn rejects_hostile_bsg_dimensions_budgets_contours_and_truncated_luts_quickly() {
    // Helper: serialize a valid small rectangle contour once.
    let valid_contour = {
        let mut g = CompGraph::new(4);
        let id = g
            .add_node(CompOp::RotoMask {
                width: 8,
                height: 8,
                mask: RotoMask::new(RotoContour::rectangle(1.0, 1.0, 5.0, 5.0)),
            })
            .unwrap();
        let ng = comp_graph_to_nodegraph(&g).unwrap();
        match &ng.node(NgNodeId(id)).unwrap().params[2].1 {
            Value::Text(s) => s.clone(),
            other => panic!("expected contour text, got {other:?}"),
        }
    };

    // 1. Hostile `encoding=solid` with 22-char payload declaring > MAX_SOURCE_DIM (16385x16385)
    //    is rejected per-axis on open, convert, and raw/bridged eval; 3 x 16384x16384 (12 GiB >
    //    8 GiB graph budget) is rejected by MAX_BRIDGE_GRAPH_PIXELS before any allocation.
    let giant_solid_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=16385;height=16385;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\nedges\n"
    );
    assert!(matches!(
        open_compositor_document(&giant_solid_bsg),
        Err(BridgeError::BadParam { node: 1, ref param, .. }) if param == "dimensions"
    ));
    // Even if opened directly via GraphDocument::open, both conversion and evaluation reject immediately.
    let mut raw_solid_doc =
        GraphDocument::open(&giant_solid_bsg, &TestNoAssets, &register_compositor_kinds).unwrap();
    assert!(matches!(
        document_to_comp_graph(&raw_solid_doc, 16),
        Err(BridgeError::BadParam { node: 1, ref param, .. }) if param == "dimensions"
    ));
    assert!(eval_document_image(&mut raw_solid_doc, 1).is_err());
    assert!(raw_solid_doc.evaluate(NgNodeId(1), "out").is_err());

    let three_16k_solid_bsg = format!(
        "schema=1\nkind=graph\nnodes\n\
         1,{COMP_SOURCE},0,0,width=16384;height=16384;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n\
         2,{COMP_SOURCE},0,140,width=16384;height=16384;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n\
         3,{COMP_SOURCE},0,280,width=16384;height=16384;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n\
         edges\n"
    );
    assert!(matches!(
        open_compositor_document(&three_16k_solid_bsg),
        Err(BridgeError::BadParam { node: 3, ref param, .. }) if param == "dimensions"
    ));
    let mut raw_three_16k = GraphDocument::open(
        &three_16k_solid_bsg,
        &TestNoAssets,
        &register_compositor_kinds,
    )
    .unwrap();
    assert!(matches!(
        document_to_comp_graph(&raw_three_16k, 16),
        Err(BridgeError::BadParam { node: 3, ref param, .. }) if param == "dimensions"
    ));
    assert!(matches!(
        eval_document_image(&mut raw_three_16k, 1),
        Err(BridgeError::BadParam { node: 3, ref param, .. }) if param == "dimensions"
    ));

    // 2. Hostile `comp.roto_mask` declaring 16384x16384 -> rejected at open, convert, and eval!
    let giant_roto_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_ROTO_MASK},0,0,width=16384;height=16384;contour={valid_contour};feather=0;invert=false;opacity=1;h00=1;h01=0;h02=0;h10=0;h11=1;h12=0;h20=0;h21=0;h22=1\nedges\n"
    );
    assert!(matches!(
        open_compositor_document(&giant_roto_bsg),
        Err(BridgeError::BadParam { node: 1, ref param, .. }) if param == "dimensions"
    ));
    let mut raw_roto_doc =
        GraphDocument::open(&giant_roto_bsg, &TestNoAssets, &register_compositor_kinds).unwrap();
    assert!(document_to_comp_graph(&raw_roto_doc, 16).is_err());
    assert!(raw_roto_doc.evaluate(NgNodeId(1), "out").is_err());

    // 3. Multi-node allocation bomb: 40 nodes each declaring 4096x4096 `solid` (671.1M px > 536.9M budget).
    let mut multi_solid_bsg = String::from("schema=1\nkind=graph\nnodes\n");
    for id in 1..=40 {
        multi_solid_bsg.push_str(&format!(
            "{id},{COMP_SOURCE},0,{},width=4096;height=4096;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n",
            id * 100
        ));
    }
    multi_solid_bsg.push_str("edges\n");
    assert!(matches!(
        open_compositor_document(&multi_solid_bsg),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));
    let mut raw_multi_doc =
        GraphDocument::open(&multi_solid_bsg, &TestNoAssets, &register_compositor_kinds).unwrap();
    assert!(matches!(
        document_to_comp_graph(&raw_multi_doc, 64),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));
    assert!(matches!(
        eval_document_image(&mut raw_multi_doc, 1),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));

    // 4. Multi-node `comp.roto_mask` budget bomb: 40 nodes x 4096x4096.
    let mut multi_roto_bsg = String::from("schema=1\nkind=graph\nnodes\n");
    for id in 1..=40 {
        multi_roto_bsg.push_str(&format!(
            "{id},{COMP_ROTO_MASK},0,{},width=4096;height=4096;contour={valid_contour};feather=0;invert=false;opacity=1;h00=1;h01=0;h02=0;h10=0;h11=1;h12=0;h20=0;h21=0;h22=1\n",
            id * 100
        ));
    }
    multi_roto_bsg.push_str("edges\n");
    assert!(matches!(
        open_compositor_document(&multi_roto_bsg),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));

    // 5. Chained-node evaluation memory bombs: ONE in-budget 4096x4096 source followed by 40 chained
    //    `comp.gaussian_blur` or `comp.transform_over` nodes (41 * 256 MiB = 10.25 GiB > 8 GiB budget)
    //    must be rejected BEFORE evaluation allocates any cached intermediate frames!
    let mut blur_chain_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=4096;height=4096;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n"
    );
    let mut blur_edges = String::from("edges\n");
    for id in 2..=41 {
        blur_chain_bsg.push_str(&format!(
            "{id},{COMP_GAUSSIAN_BLUR},{},0,sigma_x=1;sigma_y=1\n",
            id * 240
        ));
        blur_edges.push_str(&format!("{}.out,{id}.in\n", id - 1));
    }
    blur_chain_bsg.push_str(&blur_edges);
    assert!(matches!(
        open_compositor_document(&blur_chain_bsg),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));
    let mut raw_blur_chain =
        GraphDocument::open(&blur_chain_bsg, &TestNoAssets, &register_compositor_kinds).unwrap();
    assert!(matches!(
        document_to_comp_graph(&raw_blur_chain, 64),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));
    assert!(matches!(
        eval_document_image(&mut raw_blur_chain, 41),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));

    let mut over_chain_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=4096;height=4096;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n"
    );
    let mut over_edges = String::from("edges\n");
    for id in 2..=41 {
        over_chain_bsg.push_str(&format!(
            "{id},{COMP_TRANSFORM_OVER},{},0,dx=0;dy=0\n",
            id * 240
        ));
        over_edges.push_str(&format!("{}.out,{id}.bg\n{}.out,{id}.fg\n", id - 1, id - 1));
    }
    over_chain_bsg.push_str(&over_edges);
    assert!(matches!(
        open_compositor_document(&over_chain_bsg),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));
    let mut raw_over_chain =
        GraphDocument::open(&over_chain_bsg, &TestNoAssets, &register_compositor_kinds).unwrap();
    assert!(matches!(
        eval_document_image(&mut raw_over_chain, 41),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));

    // 6. Node-count limit bomb (> MAX_BRIDGE_NODES = 4096 tiny 4x4 nodes) rejected on untrusted
    //    .bsg open/eval, while in-memory CompGraph::new(n > 4096) still encodes and converts when
    //    the caller supplies an explicit max_nodes ceiling.
    let mut many_nodes_bsg = String::from("schema=1\nkind=graph\nnodes\n");
    let mut many_nodes_comp = CompGraph::new(MAX_BRIDGE_NODES + 4);
    let tiny = ImageRgba::filled(4, 4, 64, [0.0, 0.0, 0.0, 1.0]).unwrap();
    for id in 1..=(MAX_BRIDGE_NODES + 1) {
        many_nodes_bsg.push_str(&format!(
            "{id},{COMP_SOURCE},0,{},width=4;height=4;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n",
            id * 10
        ));
        many_nodes_comp
            .add_node(CompOp::Source(tiny.clone()))
            .unwrap();
    }
    many_nodes_bsg.push_str("edges\n");
    assert_eq!(
        open_compositor_document(&many_nodes_bsg).err(),
        Some(BridgeError::NodeLimitExceeded)
    );
    let mut raw_many_doc =
        GraphDocument::open(&many_nodes_bsg, &TestNoAssets, &register_compositor_kinds).unwrap();
    assert_eq!(
        eval_document_image(&mut raw_many_doc, 1).err(),
        Some(BridgeError::NodeLimitExceeded)
    );
    let encoded_many_ng = comp_graph_to_nodegraph(&many_nodes_comp)
        .expect("encode path must not cap CompGraph nodes");
    assert_eq!(encoded_many_ng.node_count(), MAX_BRIDGE_NODES + 1);
    let rt_many_comp =
        nodegraph_to_comp_graph(&encoded_many_ng, MAX_BRIDGE_NODES + 4).expect("caller max_nodes");
    assert_eq!(rt_many_comp.node_count(), MAX_BRIDGE_NODES + 1);

    // 7. Encode path does not impose untrusted-document pixel budgets on in-memory CompGraphs,
    //    while opening the serialized .bsg through `open_compositor_document` still enforces the
    //    untrusted-document budget.
    let mut large_roto_comp = CompGraph::new(64);
    let base_rect = RotoMask::new(RotoContour::rectangle(10.0, 10.0, 100.0, 100.0));
    for _ in 0..40 {
        large_roto_comp
            .add_node(CompOp::RotoMask {
                width: 4096,
                height: 4096,
                mask: base_rect.clone(),
            })
            .unwrap();
    }
    let large_roto_bsg = comp_graph_to_text(&large_roto_comp)
        .expect("encode path must serialize in-memory CompGraphs without untrusted pixel caps");
    assert!(matches!(
        open_compositor_document(&large_roto_bsg),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));

    let mut large_chain_comp = CompGraph::new(64);
    let mut prev_id = large_chain_comp
        .add_node(CompOp::RotoMask {
            width: 4096,
            height: 4096,
            mask: base_rect,
        })
        .unwrap();
    for _ in 0..40 {
        prev_id = large_chain_comp
            .add_node(CompOp::GaussianBlur {
                input: prev_id,
                sigma_x: 1.0,
                sigma_y: 1.0,
            })
            .unwrap();
    }
    let large_chain_bsg = comp_graph_to_text(&large_chain_comp)
        .expect("encode path must serialize chained CompGraphs without untrusted pixel caps");
    assert!(matches!(
        open_compositor_document(&large_chain_bsg),
        Err(BridgeError::BadParam { ref param, .. }) if param == "dimensions"
    ));

    // 8. Hostile cubic-Bezier contour (1e6 handle bomb) reaching `comp.roto_mask` via `.bsg`.
    let hostile_mask = RotoMask::new(RotoContour::cubic_bezier(vec![
        BezierVertex::smooth([10.0, 10.0], [10.0, 10.0], [1.0e6, 1.0e6]),
        BezierVertex::smooth([50.0, 50.0], [-1.0e6, 1.0e6], [50.0, 50.0]),
    ]));
    let mut hostile_comp = CompGraph::new(4);
    let hostile_id = hostile_comp
        .add_node(CompOp::RotoMask {
            width: 64,
            height: 64,
            mask: hostile_mask,
        })
        .unwrap();
    let hostile_bsg = comp_graph_to_text(&hostile_comp).unwrap();
    let mut hostile_doc = open_compositor_document(&hostile_bsg).unwrap();
    assert!(eval_document_image(&mut hostile_doc, hostile_id).is_err());
    assert!(hostile_comp.eval(hostile_id).is_err());

    // 9. Truncated binary payloads claiming huge capacities (Baked LUT size=129, Cube LUT size=65,
    //    Contour n=MAX_CONTOUR_VERTICES) must be rejected BEFORE `with_capacity` allocates megabytes.
    // Baked LUT header: tag=1, size=129 (129^3 * 16 = ~34 MB), domain=Linear(6 f32s), 0 data bytes.
    let mut trunc_baked = vec![1_u8];
    trunc_baked.extend_from_slice(&129_u32.to_le_bytes());
    trunc_baked.push(0_u8);
    for v in [0.0_f32, 0.0, 0.0, 1.0, 1.0, 1.0] {
        trunc_baked.extend_from_slice(&v.to_le_bytes());
    }
    let trunc_baked_b64 = b64u_encode_test(&trunc_baked);
    let trunc_baked_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=4;height=4;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n2,{COMP_LUT3D},240,0,interpolation=trilinear;lut={trunc_baked_b64}\nedges\n1.out,2.in\n"
    );
    let mut trunc_baked_doc = open_compositor_document(&trunc_baked_bsg).unwrap();
    assert!(matches!(
        document_to_comp_graph(&trunc_baked_doc, 16),
        Err(BridgeError::BadParam { node: 2, ref param, ref detail })
            if param == "lut" && detail.contains("truncated")
    ));
    assert!(eval_document_image(&mut trunc_baked_doc, 2).is_err());

    // Cube LUT header: tag=0, size=65 (65^3 * 24 = ~6.6 MB), domain min/max (6 f64s), 0 data bytes.
    let mut trunc_cube = vec![0_u8];
    trunc_cube.extend_from_slice(&65_u32.to_le_bytes());
    for v in [0.0_f64, 0.0, 0.0, 1.0, 1.0, 1.0] {
        trunc_cube.extend_from_slice(&v.to_le_bytes());
    }
    let trunc_cube_b64 = b64u_encode_test(&trunc_cube);
    let trunc_cube_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=4;height=4;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n2,{COMP_LUT3D},240,0,interpolation=trilinear;lut={trunc_cube_b64}\nedges\n1.out,2.in\n"
    );
    let trunc_cube_doc = open_compositor_document(&trunc_cube_bsg).unwrap();
    assert!(matches!(
        document_to_comp_graph(&trunc_cube_doc, 16),
        Err(BridgeError::BadParam { node: 2, ref param, ref detail })
            if param == "lut" && detail.contains("truncated")
    ));

    // Truncated Bezier contour header: tag=1, n=MAX_CONTOUR_VERTICES, 0 vertex bytes.
    let mut trunc_contour = vec![1_u8];
    trunc_contour.extend_from_slice(&(MAX_CONTOUR_VERTICES as u32).to_le_bytes());
    let trunc_contour_b64 = b64u_encode_test(&trunc_contour);
    let trunc_contour_bsg = format!(
        "schema=1\nkind=graph\nnodes\n1,{COMP_ROTO_MASK},0,0,width=8;height=8;contour={trunc_contour_b64};feather=0;invert=false;opacity=1;h00=1;h01=0;h02=0;h10=0;h11=1;h12=0;h20=0;h21=0;h22=1\nedges\n"
    );
    let trunc_contour_doc = open_compositor_document(&trunc_contour_bsg).unwrap();
    assert!(matches!(
        document_to_comp_graph(&trunc_contour_doc, 16),
        Err(BridgeError::BadParam { node: 1, ref param, ref detail })
            if param == "contour" && detail.contains("truncated")
    ));
}

#[test]
fn eight_k_comp_graph_and_bsg_roundtrip_respects_config_ceiling() {
    // CompositorConfig allows comp315_max_dim up to 8192 (MAX_MASK_DIM).
    assert_eq!(MAX_MASK_DIM, 8_192);

    // 1. Full 8K-width (8192x16) and 8K-height (16x8192) CompGraph -> .bsg -> GraphDocument -> eval parity.
    for &(w, h) in &[(MAX_MASK_DIM, 16), (16, MAX_MASK_DIM)] {
        let src = ImageRgba::filled(w, h, MAX_MASK_DIM, [0.3, 0.5, 0.7, 1.0]).unwrap();
        let mut comp = CompGraph::new(16);
        let src_id = comp.add_node(CompOp::Source(src)).unwrap();
        let roto_id = comp
            .add_node(CompOp::RotoMask {
                width: w,
                height: h,
                mask: RotoMask::new(RotoContour::rectangle(
                    2.0,
                    2.0,
                    (w - 4) as f64,
                    (h - 4) as f64,
                ))
                .with_feather(4.0),
            })
            .unwrap();
        let masked_id = comp
            .add_node(CompOp::ApplyMask {
                input: src_id,
                mask: roto_id,
                mode: MaskMode::Multiply,
                invert: false,
                mix: 1.0,
            })
            .unwrap();
        let grade_id = comp
            .add_node(CompOp::ColorGrade {
                input: masked_id,
                grade: ColorWheelsGrade {
                    exposure_stops: 0.25,
                    ..ColorWheelsGrade::default()
                },
            })
            .unwrap();

        let bsg = comp_graph_to_text(&comp).expect("8K CompGraph must serialize");
        let mut doc = open_compositor_document(&bsg).expect("8K .bsg must open");
        let mut rt = document_to_comp_graph(&doc, 16).expect("8K .bsg must convert back");
        let orig_img = comp.eval(grade_id).unwrap();
        let rt_img = rt.eval(grade_id).unwrap();
        let doc_img = eval_document_image(&mut doc, grade_id).unwrap();
        assert_images_bit_exact(&orig_img, &rt_img, "8K comp roundtrip");
        assert_images_bit_exact(&orig_img, &doc_img, "8K document eval parity");
    }

    // 2. Full 8192x8192 graphs: Source + RotoMask + ApplyMask (3 * 8192^2 = 201M px) and up to
    //    8 * 8192^2 == MAX_BRIDGE_GRAPH_PIXELS open cleanly, while 9 * 8192^2 is rejected.
    let valid_contour = {
        let mut g = CompGraph::new(4);
        let id = g
            .add_node(CompOp::RotoMask {
                width: 8,
                height: 8,
                mask: RotoMask::new(RotoContour::rectangle(1.0, 1.0, 5.0, 5.0)),
            })
            .unwrap();
        let ng = comp_graph_to_nodegraph(&g).unwrap();
        match &ng.node(NgNodeId(id)).unwrap().params[2].1 {
            Value::Text(s) => s.clone(),
            other => panic!("expected contour text, got {other:?}"),
        }
    };
    let three_node_8k_roto_bsg = format!(
        "schema=1\nkind=graph\nnodes\n\
         1,{COMP_SOURCE},0,0,width=8192;height=8192;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n\
         2,{COMP_ROTO_MASK},0,140,width=8192;height=8192;contour={valid_contour};feather=16;invert=false;opacity=1;h00=1;h01=0;h02=0;h10=0;h11=1;h12=0;h20=0;h21=0;h22=1\n\
         3,{COMP_APPLY_MASK},240,0,mode=multiply;invert=false;mix=1\n\
         edges\n1.out,3.in\n2.out,3.mask\n"
    );
    assert!(
        open_compositor_document(&three_node_8k_roto_bsg).is_ok(),
        "8K Source + RotoMask + ApplyMask must open cleanly"
    );

    // Checks the MAX_BRIDGE_GRAPH_PIXELS budget boundary on open only (not evaluated in unit
    // tests to avoid allocating 8 GiB of cached RGBA32F frames).
    let mut eight_node_8k_bsg = format!(
        "schema=1\nkind=graph\nnodes\n\
         1,{COMP_SOURCE},0,0,width=8192;height=8192;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n"
    );
    let mut eight_edges = String::from("edges\n");
    for id in 2..=8 {
        eight_node_8k_bsg.push_str(&format!(
            "{id},{COMP_GAUSSIAN_BLUR},{},0,sigma_x=1;sigma_y=1\n",
            id * 240
        ));
        eight_edges.push_str(&format!("{}.out,{id}.in\n", id - 1));
    }
    eight_node_8k_bsg.push_str(&eight_edges);
    assert_eq!(8 * 8192 * 8192, MAX_BRIDGE_GRAPH_PIXELS);
    assert!(open_compositor_document(&eight_node_8k_bsg).is_ok());

    let mut nine_node_8k_bsg = format!(
        "schema=1\nkind=graph\nnodes\n\
         1,{COMP_SOURCE},0,0,width=8192;height=8192;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n"
    );
    let mut nine_edges = String::from("edges\n");
    for id in 2..=9 {
        nine_node_8k_bsg.push_str(&format!(
            "{id},{COMP_GAUSSIAN_BLUR},{},0,sigma_x=1;sigma_y=1\n",
            id * 240
        ));
        nine_edges.push_str(&format!("{}.out,{id}.in\n", id - 1));
    }
    nine_node_8k_bsg.push_str(&nine_edges);
    assert!(matches!(
        open_compositor_document(&nine_node_8k_bsg),
        Err(BridgeError::BadParam { node: 9, ref param, .. }) if param == "dimensions"
    ));
}

#[test]
fn pre_existing_large_graphs_and_panoramas_encode_decode_and_evaluate() {
    // 1. Pre-existing multi-node graph with several large image nodes (2 x 2048x1024 sources +
    //    8 pre-existing operators = 10 large image nodes, 0 roto-mask nodes) encodes, reopens,
    //    and evaluates with bit-exact parity against pre-existing CompGraph::eval.
    {
        let (w, h) = (2048, 1024);
        let bg = ImageRgba::filled(w, h, 4096, [0.12, 0.24, 0.42, 1.0]).unwrap();
        let fg = ImageRgba::filled(w, h, 4096, [0.65, 0.30, 0.20, 1.0]).unwrap();
        let mut comp = CompGraph::new(32);
        let bg_id = comp.add_node(CompOp::Source(bg)).unwrap();
        let fg_id = comp.add_node(CompOp::Source(fg)).unwrap();
        let key_id = comp
            .add_node(CompOp::ChromaKey {
                input: fg_id,
                params: ChromaKeyParams::default(),
            })
            .unwrap();
        let g1 = comp
            .add_node(CompOp::ColorGrade {
                input: key_id,
                grade: ColorWheelsGrade {
                    exposure_stops: 0.2,
                    ..ColorWheelsGrade::default()
                },
            })
            .unwrap();
        let g2 = comp
            .add_node(CompOp::ColorGrade {
                input: g1,
                grade: ColorWheelsGrade {
                    saturation: 1.1,
                    ..ColorWheelsGrade::default()
                },
            })
            .unwrap();
        let blur1 = comp
            .add_node(CompOp::GaussianBlur {
                input: g2,
                sigma_x: 0.5,
                sigma_y: 0.5,
            })
            .unwrap();
        let warp = comp
            .add_node(CompOp::PlanarWarp {
                input: blur1,
                homography: Homography::identity(),
            })
            .unwrap();
        let over = comp
            .add_node(CompOp::TransformOver {
                bg: bg_id,
                fg: warp,
                dx: 0.0,
                dy: 0.0,
            })
            .unwrap();
        let merge = comp
            .add_node(CompOp::Merge {
                bg: bg_id,
                fg: over,
                mode: MergeMode::Screen,
                mix: 0.5,
            })
            .unwrap();
        let out_id = comp
            .add_node(CompOp::ColorGrade {
                input: merge,
                grade: ColorWheelsGrade {
                    gain: [1.05, 1.0, 0.95],
                    ..ColorWheelsGrade::default()
                },
            })
            .unwrap();

        let bsg = comp_graph_to_text(&comp).expect("10-node large pre-existing graph must encode");
        let mut doc = open_compositor_document(&bsg).expect("10-node large graph must open");
        let mut rt = document_to_comp_graph(&doc, 32).expect("10-node large graph must convert");
        let expected = comp.eval(out_id).unwrap();
        let rt_img = rt.eval(out_id).unwrap();
        let doc_img = eval_document_image(&mut doc, out_id).unwrap();
        assert_images_bit_exact(&expected, &rt_img, "pre-existing 10-node large graph rt");
        assert_images_bit_exact(&expected, &doc_img, "pre-existing 10-node large graph doc");
    }

    // 2. Pre-existing UHD 4K (3840x2160) graph with 24 image nodes (> 16 nodes!) opens cleanly.
    {
        let mut uhd_bsg = format!(
            "schema=1\nkind=graph\nnodes\n\
             1,{COMP_SOURCE},0,0,width=3840;height=2160;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n\
             2,{COMP_SOURCE},0,140,width=3840;height=2160;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\n"
        );
        let mut uhd_edges = String::from("edges\n1.out,24.bg\n");
        for id in 3..=23 {
            uhd_bsg.push_str(&format!(
                "{id},{COMP_GAUSSIAN_BLUR},{},0,sigma_x=1;sigma_y=1\n",
                id * 240
            ));
            uhd_edges.push_str(&format!("{}.out,{id}.in\n", id - 1));
        }
        uhd_bsg.push_str(&format!("24,{COMP_TRANSFORM_OVER},5760,0,dx=0;dy=0\n"));
        uhd_edges.push_str("23.out,24.fg\n");
        uhd_bsg.push_str(&uhd_edges);
        let _ = open_compositor_document(&uhd_bsg).expect("24-node UHD 4K graph must open cleanly");
    }

    // 3. Pre-existing 4096x4096 source followed by 12 operators (13 nodes > old 8-node limit)
    //    encodes, opens, and converts cleanly.
    {
        let mut comp = CompGraph::new(32);
        let src = ImageRgba::filled(4096, 4096, 4096, [0.25, 0.5, 0.75, 1.0]).unwrap();
        let mut prev = comp.add_node(CompOp::Source(src)).unwrap();
        for _ in 0..12 {
            prev = comp
                .add_node(CompOp::ColorGrade {
                    input: prev,
                    grade: ColorWheelsGrade {
                        exposure_stops: 0.05,
                        ..ColorWheelsGrade::default()
                    },
                })
                .unwrap();
        }
        let bsg = comp_graph_to_text(&comp).expect("4096^2 + 12 ops must encode");
        let doc = open_compositor_document(&bsg).expect("4096^2 + 12 ops must open");
        let rt = document_to_comp_graph(&doc, 32).expect("4096^2 + 12 ops must convert");
        assert_eq!(rt.node_count(), 13);
    }

    // 4. Panorama Source wider than 8192 (12000x2000 = 24M px, 12000 <= MAX_SOURCE_DIM)
    //    encodes, reopens, converts, and evaluates cleanly.
    {
        assert_eq!(MAX_SOURCE_DIM, 16_384);
        let pano = ImageRgba::filled(12_000, 2_000, MAX_SOURCE_DIM, [0.2, 0.4, 0.6, 1.0]).unwrap();
        let mut comp = CompGraph::new(8);
        let src_id = comp.add_node(CompOp::Source(pano)).unwrap();
        let grade_id = comp
            .add_node(CompOp::ColorGrade {
                input: src_id,
                grade: ColorWheelsGrade {
                    gain: [1.2, 1.0, 0.8],
                    ..ColorWheelsGrade::default()
                },
            })
            .unwrap();
        let bsg = comp_graph_to_text(&comp).expect("12000x2000 panorama CompGraph must encode");
        let mut doc = open_compositor_document(&bsg).expect("12000x2000 panorama .bsg must reopen");
        let rt = document_to_comp_graph(&doc, 8).expect("12000x2000 panorama must convert back");
        assert_eq!(rt.node_count(), 2);
        let expected = comp.eval(grade_id).unwrap();
        let doc_img = eval_document_image(&mut doc, grade_id).unwrap();
        assert_eq!((doc_img.width, doc_img.height), (12_000, 2_000));
        assert_eq!(
            doc_img.get(0, 0)[0].to_bits(),
            expected.get(0, 0)[0].to_bits()
        );
        assert_eq!(
            doc_img.get(11_999, 1_999)[2].to_bits(),
            expected.get(11_999, 1_999)[2].to_bits()
        );
    }

    // 5. Non-solid gradient 12000x32 panorama (`rgba32f_b64u` encoding) round-trips bit-exactly.
    {
        let (w, h) = (12_000, 32);
        let mut pixels = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                pixels.push([(x as f32) / (w as f32), (y as f32) / (h as f32), 0.5, 1.0]);
            }
        }
        let img = ImageRgba::from_pixels(w, h, MAX_SOURCE_DIM, pixels).unwrap();
        let mut comp = CompGraph::new(8);
        let s = comp.add_node(CompOp::Source(img)).unwrap();
        let g = comp
            .add_node(CompOp::GaussianBlur {
                input: s,
                sigma_x: 0.75,
                sigma_y: 0.75,
            })
            .unwrap();
        let bsg = comp_graph_to_text(&comp).unwrap();
        let mut doc = open_compositor_document(&bsg).unwrap();
        let mut rt = document_to_comp_graph(&doc, 8).unwrap();
        let orig_img = comp.eval(g).unwrap();
        let rt_img = rt.eval(g).unwrap();
        let doc_img = eval_document_image(&mut doc, g).unwrap();
        assert_images_bit_exact(&orig_img, &rt_img, "12000x32 gradient panorama rt");
        assert_images_bit_exact(&orig_img, &doc_img, "12000x32 gradient panorama doc");
    }

    // 6. Full 16384x8192 equirectangular (360°) solid panorama (134.2M px = 2 GiB, above 8192^2)
    //    encodes, opens, converts, and evaluates cleanly; drops buffers between phases so peak
    //    RAM stays bounded in unit tests.
    {
        let (w, h) = (16_384, 8_192);
        let px = [0.25_f32, 0.5, 0.75, 1.0];
        let bsg = {
            let pano = ImageRgba::filled(w, h, MAX_SOURCE_DIM, px).unwrap();
            let mut comp = CompGraph::new(4);
            let src_id = comp.add_node(CompOp::Source(pano)).unwrap();
            assert_eq!(src_id, 1);
            comp_graph_to_text(&comp).expect("16384x8192 panorama CompGraph must encode")
        };

        let mut doc = open_compositor_document(&bsg).expect("16384x8192 panorama .bsg must open");

        {
            let mut rt =
                document_to_comp_graph(&doc, 4).expect("16384x8192 panorama must convert back");
            assert_eq!(rt.node_count(), 1);
            let rt_img = rt
                .eval(1)
                .expect("16384x8192 panorama CompGraph must evaluate");
            assert_eq!((rt_img.width, rt_img.height), (w, h));
            for &(x, y) in &[(0, 0), (w / 2, h / 2), (w - 1, h - 1)] {
                for (actual, expected) in rt_img.get(x, y).iter().zip(&px) {
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
            }
        }

        {
            let doc_img = eval_document_image(&mut doc, 1)
                .expect("16384x8192 panorama GraphDocument must evaluate");
            assert_eq!((doc_img.width, doc_img.height), (w, h));
            for &(x, y) in &[(0, 0), (w / 2, h / 2), (w - 1, h - 1)] {
                for (actual, expected) in doc_img.get(x, y).iter().zip(&px) {
                    assert_eq!(actual.to_bits(), expected.to_bits());
                }
            }
        }
        drop(doc);

        // Single 16384x16384 solid source (268.4M px = 4 GiB <= MAX_BRIDGE_GRAPH_PIXELS) also
        // opens cleanly (budget-boundary check only, not evaluated to avoid a 4+ GiB allocation).
        let single_16k_bsg = format!(
            "schema=1\nkind=graph\nnodes\n1,{COMP_SOURCE},0,0,width=16384;height=16384;encoding=solid;data=AAAAAAAAAAAAAAAAAAAAAA\nedges\n"
        );
        assert!(
            open_compositor_document(&single_16k_bsg).is_ok(),
            "single 16384x16384 source must open within MAX_SOURCE_DIM and MAX_BRIDGE_GRAPH_PIXELS"
        );
    }
}
