//! Semantic selectors: vocabulary, combinators, fail-closed errors, determinism across runs and
//! sessions, stability after dimension edits, and the parametric `EdgeSelector` mapping.

mod common;

use agent_api::JsonValue;
use agent_model::inspect::{InspectRequest, inspect};
use agent_model::kernel::occt;
use agent_model::select::topo;
use agent_model::select::{Kind, Resolver, parametric};
use agent_model::{BrepBackend, ErrorCode, EvalOptions, KernelTag, ModelError, ModelSession};
use common::{backends, get, session, text};

fn plate_src(w: f64, d: f64, t: f64) -> String {
    format!(
        "plate = box({w}, {d}, {t}) | holes(d=6.6, at=[(10,10), ({x}, 10), (10, {y}), ({x}, {y})])\n\
         boss = cylinder(d=24, h=20) | on(plate.top) | align(x, center, plate) | align(y, center, plate)\n\
         part = plate | union(boss)\n",
        x = w - 10.0,
        y = d - 10.0
    )
}

fn built(backend: BrepBackend, src: &str) -> ModelSession {
    let mut s = session(backend);
    s.eval(src, &EvalOptions::default())
        .unwrap_or_else(|e| panic!("{backend:?}: {e}"));
    s
}

fn select(s: &ModelSession, part: &str, selector: &str) -> Result<JsonValue, ModelError> {
    inspect(
        s,
        &InspectRequest {
            what: Some("select".into()),
            part: Some(part.into()),
            selector: Some(selector.into()),
            ..InspectRequest::default()
        },
    )
}

fn count(s: &ModelSession, part: &str, selector: &str) -> i64 {
    let v = select(s, part, selector).unwrap_or_else(|e| panic!("`{selector}`: {e}"));
    get(&v, &["count"]).as_i64().unwrap()
}

fn refs(v: &JsonValue) -> Vec<String> {
    get(v, &["items"])
        .as_array()
        .unwrap()
        .iter()
        .map(|it| {
            it.get("ref")
                .and_then(JsonValue::as_str)
                .unwrap_or("-")
                .to_string()
        })
        .collect()
}

#[test]
fn vocabulary_counts_on_plate_with_holes_and_boss() {
    for b in backends() {
        let s = built(b, &plate_src(80.0, 50.0, 8.0));
        let c = |sel: &str| count(&s, "plate", sel);
        assert_eq!(c("vertical"), 4, "{b:?}");
        assert_eq!(c("top"), 1, "{b:?}");
        assert_eq!(c("bottom"), 1);
        assert_eq!(c("sides"), 4);
        assert_eq!(c("front"), 1);
        assert_eq!(c("bore"), 4, "{b:?}");
        assert_eq!(c("planar"), 6);
        assert_eq!(c("top.outer_rim"), 4, "{b:?}");
        assert_eq!(c("top.inner_rim"), 4, "{b:?}");
        assert_eq!(c("top_rim"), 8);
        assert_eq!(c("bottom_rim"), 8);
        assert_eq!(c("horizontal"), 16, "{b:?}");
        assert_eq!(c("circular"), 8, "{b:?}");
        assert_eq!(c("radius(3.3)"), 8, "{b:?}");
        assert_eq!(c("diameter(min=6, max=7)"), 8);
        assert_eq!(c("near(80, 0, 4)"), 1);
        assert_eq!(c("near(80, 0, 4).vertical"), 1);
        // Combinators and function forms.
        assert_eq!(c("vertical | top.outer_rim"), 8);
        assert_eq!(c("vertical + top.outer_rim"), 8);
        assert_eq!(c("top_rim - top.inner_rim"), 4);
        assert_eq!(c("top_rim & circular"), 4);
        assert_eq!(c("and(top_rim, circular)"), 4);
        assert_eq!(c("or(vertical, bottom.outer_rim)"), 8);
        assert_eq!(c("sharp"), 20, "{b:?}");
        assert_eq!(c("all"), 20);
        assert_eq!(c("not(circular)"), 12);
        assert_eq!(c("sides & !front"), 3);
        assert_eq!(c("area(min=3000)"), 2, "{b:?} top and bottom faces");
        assert_eq!(c("length(80)"), 4);
        // Feature provenance: holes and the plate box.
        assert_eq!(c("feature(\"holes\")"), 4, "{b:?}");
        assert_eq!(c("feature(plate).top"), 1);
        let s2 = |sel: &str| count(&s, "part", sel);
        assert_eq!(
            s2("boss"),
            1,
            "{b:?}: the boss cylinder is off the silhouette"
        );
        assert_eq!(s2("top"), 1, "{b:?}: the boss top is the highest face");
        assert_eq!(s2("feature(\"boss\").top"), 1);
        assert_eq!(s2("feature(\"boss\").base_junction"), 1, "{b:?}");
        assert_eq!(s2("feature(plate).top"), 1);
        // Four hole rims plus the boss junction are inner loops of the plate top.
        assert_eq!(s2("feature(plate).top.inner_rim"), 5, "{b:?}");
        // Positional words pick faces at the extreme of the context.
        let v = select(&s, "part", "top").unwrap();
        let z = get(&v, &["items"]).as_array().unwrap()[0]
            .get("at")
            .unwrap()
            .as_array()
            .unwrap()[2]
            .as_f64()
            .unwrap();
        assert!((z - 28.0).abs() < 1e-6, "{b:?}: {}", text(&v));
    }
}

#[test]
fn selectors_fail_closed_with_hints() {
    let s = built(BrepBackend::Faceted, &plate_src(80.0, 50.0, 8.0));
    // Empty result.
    let e = select(&s, "plate", "boss").unwrap_err();
    assert_eq!(e.code, ErrorCode::BadArgument);
    assert!(e.message.contains("matched no faces"), "{e}");
    let hint = e.hint.unwrap();
    assert!(
        hint.contains("matching here") && hint.contains("top(1)"),
        "{hint}"
    );
    // Unknown word with a suggestion.
    let e = select(&s, "plate", "verticl").unwrap_err();
    assert_eq!(e.code, ErrorCode::UnknownName);
    assert!(e.hint.unwrap().contains("vertical"));
    // Unknown feature name.
    let e = select(&s, "part", "feature(\"bos\").top").unwrap_err();
    assert!(e.hint.unwrap().contains("feature(\"boss\")"));
    // Rim words need a face context; an edge selection cannot be refined by faces.
    assert!(select(&s, "plate", "outer_rim").is_err());
    assert!(select(&s, "plate", "vertical.top").is_err());
    // Fillet with an empty selector rolls back with the same fail-closed error.
    let mut s = s;
    let rev = s.rev();
    let e = s
        .eval(
            "plate = plate | chamfer(d=1, edges=fillet_faces)",
            &EvalOptions::default(),
        )
        .unwrap_err();
    assert!(e.message.contains("matched no edges"), "{e}");
    assert_eq!(s.rev(), rev);
}

#[test]
fn selector_results_are_identical_across_runs_and_sessions() {
    let selectors = [
        "vertical",
        "top.outer_rim",
        "feature(plate).top.inner_rim",
        "bore",
        "sides",
        "feature(\"boss\").base_junction",
        "horizontal & !circular",
        "near(40, 25, 28, tol=13)",
    ];
    for b in backends() {
        let runs: Vec<Vec<String>> = (0..3)
            .map(|_| {
                let s = built(b, &plate_src(80.0, 50.0, 8.0));
                selectors
                    .iter()
                    .map(|sel| {
                        // Repeated resolution in one session is identical too.
                        let a = text(&select(&s, "part", sel).unwrap());
                        let again = text(&select(&s, "part", sel).unwrap());
                        assert_eq!(a, again, "{b:?} `{sel}`");
                        a
                    })
                    .collect()
            })
            .collect();
        assert_eq!(runs[0], runs[1], "{b:?}");
        assert_eq!(runs[1], runs[2], "{b:?}");
    }
}

#[test]
fn selector_refs_are_stable_after_dimension_edits() {
    for b in backends() {
        let small = built(b, &plate_src(80.0, 50.0, 8.0));
        let large = built(b, &plate_src(110.0, 64.0, 12.0));
        for sel in [
            "vertical",
            "top.outer_rim",
            "sides",
            "top",
            "feature(\"boss\").base_junction",
            "feature(plate).top.outer_rim",
            "bottom.outer_rim",
        ] {
            let a = select(&small, "part", sel).unwrap();
            let c = select(&large, "part", sel).unwrap();
            assert_eq!(get(&a, &["count"]), get(&c, &["count"]), "{b:?} `{sel}`");
            let (ra, rc) = (refs(&a), refs(&c));
            assert!(
                ra.iter().all(|r| r != "-"),
                "{b:?} `{sel}` has refs: {ra:?}"
            );
            assert_eq!(ra, rc, "{b:?} `{sel}` refs survive the edit");
            assert_eq!(a.get("param"), c.get("param"), "{b:?} `{sel}`");
        }
        // Refs name the feature that made the geometry.
        let v = select(&small, "part", "feature(\"boss\").top").unwrap();
        assert_eq!(refs(&v), ["boss/cap_end"]);
        let v = select(&small, "plate", "vertical").unwrap();
        assert_eq!(
            refs(&v)[0],
            "plate/side_wall:0&plate/side_wall:3",
            "{b:?}: corner at the origin, ordered first"
        );
    }
}

#[test]
fn parametric_edge_selector_mapping_matches_geometry() {
    for b in backends() {
        let s = built(b, &plate_src(80.0, 50.0, 8.0));
        for (part, sel, want) in [
            ("plate", "vertical", "PrismSideEdges(f1)"),
            (
                "part",
                "feature(\"boss\").base_junction",
                "CircularJunction(f6, Start)",
            ),
            ("part", "near(80, 0, 4)", "NearPoint((80, 0, 4), 1)"),
            ("plate", "all", "AllEdges"),
        ] {
            let v = select(&s, part, sel).unwrap();
            assert_eq!(get(&v, &["param"]).as_str(), Some(want), "{b:?} `{sel}`");
            // The parametric resolution (through feature dimensions) equals the geometric one.
            let p = s.part(part).unwrap();
            let t = topo::build(&p.body, &p.prov.feats).unwrap();
            let r = Resolver {
                topo: &t,
                feats: &p.prov.feats,
                part,
            };
            let parsed = agent_model::eval::parse_selector(s.state(), sel).unwrap();
            let mut geo = r.resolve(&parsed, Kind::Edge).unwrap().ids;
            let es = parametric::edge_selector(&parsed, &p.prov.feats).unwrap();
            let mut par = parametric::resolve_edge_selector(&es, &t, &p.prov.feats);
            if sel != "near(80, 0, 4)" {
                geo.sort_unstable();
                par.sort_unstable();
                assert_eq!(geo, par, "{b:?} `{sel}`");
            } else {
                assert!(par.iter().all(|i| geo.contains(i)), "{b:?} near");
            }
        }
        // Semantic references are real parametric_cad values.
        let p = s.part("part").unwrap();
        let t = topo::build(&p.body, &p.prov.feats).unwrap();
        let attributed = t
            .faces
            .iter()
            .filter_map(|f| parametric::face_semantic_ref(&p.prov.feats, f))
            .filter(|r| r.is_face_ref())
            .count();
        assert!(attributed >= 10, "{b:?}: {attributed} attributed faces");
    }
}

#[test]
fn mesh_kernel_selectors_group_coplanar_triangles() {
    let mut s = session(BrepBackend::Faceted);
    s.eval(
        "kernel mesh\nplate = box(60, 40, 6) | holes(d=8, at=[(15, 20), (45, 20)])",
        &EvalOptions::default(),
    )
    .unwrap();
    assert_eq!(
        s.part("plate").unwrap().summary.engine.kernel(),
        KernelTag::Mesh
    );
    assert_eq!(count(&s, "plate", "top"), 1);
    assert_eq!(count(&s, "plate", "vertical"), 4);
    assert_eq!(count(&s, "plate", "bore"), 2);
    assert_eq!(count(&s, "plate", "top.outer_rim"), 4);
    assert_eq!(count(&s, "plate", "top.inner_rim"), 2);
    let v = select(&s, "plate", "top.inner_rim").unwrap();
    let item = &get(&v, &["items"]).as_array().unwrap()[0];
    assert_eq!(item.get("type").and_then(JsonValue::as_str), Some("circle"));
    assert!((item.get("r").unwrap().as_f64().unwrap() - 4.0).abs() < 1e-3);
}

#[test]
fn occt_backend_reports_analytic_surfaces() {
    if !occt::available() {
        eprintln!(
            "OCCT bridge unavailable; analytic checks skipped: {:?}",
            occt::status()
        );
        return;
    }
    let s = built(BrepBackend::Occt, &plate_src(80.0, 50.0, 8.0));
    let v = select(&s, "part", "boss").unwrap();
    let item = &get(&v, &["items"]).as_array().unwrap()[0];
    assert_eq!(
        item.get("type").and_then(JsonValue::as_str),
        Some("cylinder")
    );
    assert_eq!(item.get("r").unwrap().as_f64(), Some(12.0));
    assert_eq!(count(&s, "part", "cylindrical"), 5);
}
