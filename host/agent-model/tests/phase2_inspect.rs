//! Phase 2 inspection end to end: `features` (with its per-revision cache), `lint` on clean and
//! failing parts, selector dry runs, on-demand topics, the `tools/list` budget, and the two
//! Phase 1 follow-ups (session value cap, fused export validation before commit).

mod common;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use agent_model::diff::{estimate_tokens, to_text};
use agent_model::eval::MAX_VARS;
use agent_model::inspect::{TOPICS, inspect};
use agent_model::{BrepBackend, ErrorCode, EvalOptions, InspectRequest, ModelSession};
use common::{Client, backends, get, s, scratch, session, text};

fn run(s: &mut ModelSession, code: &str) {
    s.eval(code, &EvalOptions::default())
        .unwrap_or_else(|e| panic!("{code}\n-> {e}"));
}

fn req(what: &str, part: Option<&str>) -> InspectRequest {
    InspectRequest {
        what: Some(what.into()),
        part: part.map(str::to_string),
        ..Default::default()
    }
}

fn rules(v: &JsonValue) -> Vec<String> {
    get(v, &["findings"])
        .as_array()
        .map(|a| {
            a.iter()
                .map(|f| get(f, &["rule"]).as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default()
}

const FLANGE: &str = "plate = box(80, 50, 8) | holes(d=6, at=[(10, 10), (70, 10), (10, 40), (70, 40)])\n\
                      boss = cylinder(d=24, h=20) | on(plate.top) | align(x, center, plate) | align(y, center, plate)\n\
                      part = plate | union(boss) | bore(d=10, feature=\"boss\", through=true)";

#[test]
fn features_report_and_cache() {
    for b in backends() {
        let mut s = session(b);
        run(&mut s, FLANGE);
        let f = inspect(&s, &req("features", Some("part"))).unwrap();
        // Planar groups: the top (plate top + boss cap) and bottom faces point along z.
        let planar = get(&f, &["planar"]).as_array().unwrap();
        let dirs: Vec<&str> = planar
            .iter()
            .map(|g| get(g, &["dir"]).as_str().unwrap())
            .collect();
        assert!(
            dirs.contains(&"+z") && dirs.contains(&"-z"),
            "{b:?}: {dirs:?}"
        );
        for g in planar {
            assert!(get(g, &["area"]).as_f64().unwrap() > 0.0);
        }
        // Four plate holes plus the boss bore; the boss is an external cylinder.
        let bores = get(&f, &["bores"]).as_array().unwrap();
        let mut ds: Vec<f64> = bores
            .iter()
            .map(|h| get(h, &["d"]).as_f64().unwrap())
            .collect();
        ds.sort_by(f64::total_cmp);
        assert_eq!(ds.len(), 5, "{b:?}: {}", text(&f));
        assert!(
            (ds[0] - 6.0).abs() < 0.1 && (ds[4] - 10.0).abs() < 0.1,
            "{b:?}: {ds:?}"
        );
        let bosses = get(&f, &["bosses"]).as_array().unwrap();
        assert_eq!(bosses.len(), 1, "{b:?}");
        assert!((get(&bosses[0], &["d"]).as_f64().unwrap() - 24.0).abs() < 0.1);
        // One solid of genus 5 (four holes and the bore): V - E + F = 2 - 2g = -8.
        assert_eq!(get(&f, &["counts", "solids"]).as_i64(), Some(1));
        let wall = get(&f, &["wall_mm", "min"]).as_f64().unwrap();
        assert!(wall > 0.5 && wall <= 8.0 + 1e-6, "{b:?}: wall {wall}");
        assert!(f.get("cached").is_none());

        // Same revision: served from the cache; identical apart from the flag.
        let again = inspect(&s, &req("features", Some("part"))).unwrap();
        assert_eq!(get(&again, &["cached"]).as_bool(), Some(true));
        let strip = |v: &JsonValue| {
            let JsonValue::Object(m) = v else { panic!() };
            let mut m = m.clone();
            m.remove("cached");
            JsonValue::Object(m)
        };
        assert_eq!(strip(&again), strip(&f));

        // A new revision of the part rebuilds the report.
        run(&mut s, "part = part | fillet(r=1, edges=vertical)");
        let after = inspect(&s, &req("features", Some("part"))).unwrap();
        assert!(after.get("cached").is_none(), "{b:?}: stale cache");
        assert_eq!(
            get(&after, &["fillets"]).as_array().map(<[JsonValue]>::len),
            Some(1),
            "{b:?}: {}",
            text(&after)
        );
    }
}

#[test]
fn features_on_mesh_parts() {
    let mut s = session(BrepBackend::Faceted);
    run(&mut s, &format!("kernel mesh\n{FLANGE}"));
    let f = inspect(&s, &req("features", Some("part"))).unwrap();
    assert_eq!(get(&f, &["kernel"]).as_str(), Some("mesh"));
    assert_eq!(
        get(&f, &["bores"]).as_array().map(<[JsonValue]>::len),
        Some(5)
    );
    assert!(f.get("note").is_some());
}

#[test]
fn lint_clean_and_failing_parts() {
    for b in backends() {
        let mut s = session(b);
        run(&mut s, FLANGE);
        let v = inspect(&s, &req("lint", Some("part"))).unwrap();
        assert_eq!(
            v,
            json_obj(vec![("clean", JsonValue::Bool(true))]),
            "{b:?}: {}",
            text(&v)
        );

        // A 0.5 mm sheet with holes crowding the edge and each other.
        run(
            &mut s,
            "bad = box(30, 30, 0.5) | holes(d=4, at=[(2.5, 15), (10, 15), (14.5, 15)])",
        );
        let v = inspect(&s, &req("lint", Some("bad"))).unwrap();
        assert_eq!(get(&v, &["clean"]).as_bool(), Some(false));
        let r = rules(&v);
        for want in ["thin_wall", "hole_near_edge", "holes_too_close"] {
            assert!(
                r.iter().any(|x| x == want),
                "{b:?}: missing {want} in {r:?}"
            );
        }
        for f in get(&v, &["findings"]).as_array().unwrap() {
            for key in ["rule", "severity", "part", "hint"] {
                assert!(
                    f.get(key).is_some(),
                    "{b:?}: finding without {key}: {}",
                    text(f)
                );
            }
            assert_eq!(get(f, &["part"]).as_str(), Some("bad"));
        }
        let thin = get(&v, &["findings"])
            .as_array()
            .unwrap()
            .iter()
            .find(|f| get(f, &["rule"]).as_str() == Some("thin_wall"))
            .unwrap();
        assert!(get(thin, &["value"]).as_f64().unwrap() < get(thin, &["limit"]).as_f64().unwrap());

        // Deterministic: same findings in the same order; lint over all parts includes them.
        assert_eq!(inspect(&s, &req("lint", Some("bad"))).unwrap(), v);
        let all = inspect(&s, &req("lint", None)).unwrap();
        assert_eq!(rules(&all), rules(&v));
    }
}

#[test]
fn lint_mesh_checks() {
    let mut s = session(BrepBackend::Faceted);
    run(
        &mut s,
        "kernel mesh\nm = box(10, 10, 10) | holes(d=3, at=[(5, 5)])",
    );
    let v = inspect(&s, &req("lint", Some("m"))).unwrap();
    assert_eq!(get(&v, &["clean"]).as_bool(), Some(true), "{}", text(&v));
}

#[test]
fn select_dry_run() {
    for b in backends() {
        let mut s = session(b);
        run(&mut s, FLANGE);
        let mut r = req("select", None);
        r.selector = Some("part.top.outer_rim".into());
        let v = inspect(&s, &r).unwrap();
        assert_eq!(get(&v, &["part"]).as_str(), Some("part"));
        assert_eq!(get(&v, &["kind"]).as_str(), Some("edges"));
        assert_eq!(get(&v, &["count"]).as_i64(), Some(1), "{b:?}: {}", text(&v));
        // `top` is the highest face (the boss cap); its outer rim is the 24 mm circle.
        let item = &get(&v, &["items"]).as_array().unwrap()[0];
        assert_eq!(get(item, &["type"]).as_str(), Some("circle"));
        assert!((get(item, &["r"]).as_f64().unwrap() - 12.0).abs() < 0.05);
        // The plate on its own: four straight rim edges.
        r.selector = Some("plate.top.outer_rim".into());
        let p = inspect(&s, &r).unwrap();
        assert_eq!(get(&p, &["count"]).as_i64(), Some(4), "{b:?}: {}", text(&p));
        r.selector = Some("part.top.outer_rim".into());
        assert_eq!(inspect(&s, &r).unwrap(), v, "{b:?}: deterministic");

        // Zero matches fail closed with a hint; nothing about the session changes.
        let rev = s.rev();
        r.selector = Some("part.cylindrical & part.top & part.vertical".into());
        let e = inspect(&s, &r).unwrap_err();
        assert_eq!(e.code, ErrorCode::BadArgument);
        assert!(e.hint.is_some());
        assert_eq!(s.rev(), rev);

        // Mismatched part and a missing selector are rejected.
        let mut r = req("select", Some("plate"));
        r.selector = Some("part.top".into());
        assert!(inspect(&s, &r).is_err());
        assert!(inspect(&s, &req("select", Some("plate"))).is_err());
    }
}

#[test]
fn select_features_and_lint_over_mcp() {
    let mut c = Client::ready(BrepBackend::Faceted, None);
    let (v, err) = c.eval(FLANGE);
    assert!(!err, "{}", text(&v));
    let (v, err) = c.tool(
        "inspect",
        json_obj(vec![
            ("what", s("select")),
            ("part", s("part")),
            ("selector", s("bore")),
        ]),
    );
    assert!(!err, "{}", text(&v));
    // `bore` matches every internal cylinder: the four plate holes and the boss bore.
    assert_eq!(get(&v, &["count"]).as_i64(), Some(5), "{}", text(&v));
    let (v, err) = c.tool(
        "inspect",
        json_obj(vec![("what", s("features")), ("part", s("part"))]),
    );
    assert!(!err && v.get("planar").is_some(), "{}", text(&v));
    let (v, err) = c.tool("inspect", json_obj(vec![("what", s("lint"))]));
    assert!(!err, "{}", text(&v));
    assert_eq!(get(&v, &["clean"]).as_bool(), Some(true), "{}", text(&v));
}

#[test]
fn topics_on_demand() {
    let s = session(BrepBackend::Faceted);
    let list = inspect(&s, &req("topics", None)).unwrap();
    let names: Vec<&str> = get(&list, &["topics"])
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    for want in [
        "dsl",
        "selectors",
        "brep_ops",
        "mesh_ops",
        "placement",
        "export",
        "lint_rules",
        "errors",
    ] {
        assert!(names.contains(&want), "missing topic {want}: {names:?}");
        let v = inspect(
            &s,
            &InspectRequest {
                topic: Some(want.into()),
                ..Default::default()
            },
        )
        .unwrap();
        let doc = get(&v, &["doc"]).as_str().unwrap();
        assert!(doc.len() > 80, "{want}: doc too short");
        assert!(
            estimate_tokens(doc) <= 700,
            "{want}: doc is ~{} tokens",
            estimate_tokens(doc)
        );
    }
    assert_eq!(names.len(), TOPICS.len());
    // Every selector word and lint rule is documented where an agent will look for it.
    let doc = |t: &str| {
        TOPICS
            .iter()
            .find(|(n, _)| *n == t)
            .map(|(_, d)| *d)
            .unwrap()
    };
    for w in agent_model::select::FACE_WORDS
        .iter()
        .chain(agent_model::select::EDGE_WORDS)
    {
        assert!(doc("selectors").contains(w), "selectors topic misses `{w}`");
    }
    for rule in [
        "thin_wall",
        "hole_near_edge",
        "holes_too_close",
        "fillet_too_large",
    ] {
        assert!(
            doc("lint_rules").contains(rule),
            "lint_rules topic misses `{rule}`"
        );
    }
    let e = inspect(
        &s,
        &InspectRequest {
            topic: Some("nope".into()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(e.hint.unwrap().contains("selectors"));
}

#[test]
fn tools_list_stays_within_budget() {
    let list = agent_model::mcp::tools_list();
    let t = estimate_tokens(&to_text(&list));
    assert!(t <= 900, "tools/list ~{t} tokens (budget 900)");
    // The new inspect targets and the selector argument are advertised.
    let body = to_text(&list);
    for want in [
        "features",
        "lint",
        "select",
        "selector",
        "fillet",
        "bore",
        "pattern_radial",
    ] {
        assert!(body.contains(want), "tools/list misses `{want}`");
    }
}

#[test]
fn session_value_cap_across_requests() {
    let mut s = session(BrepBackend::Faceted);
    // Fill the cap over several requests.
    for chunk in 0..MAX_VARS / 64 {
        let code: String = (0..64)
            .map(|i| format!("v{} = {}\n", chunk * 64 + i, i))
            .collect();
        run(&mut s, &code);
    }
    let rev = s.rev();
    let e = s.eval("extra = 1", &EvalOptions::default()).unwrap_err();
    assert_eq!(e.code, ErrorCode::BadArgument);
    assert!(e.message.contains(&MAX_VARS.to_string()), "{e}");
    assert!(e.hint.as_deref().unwrap().contains("reuse"), "{e}");
    assert_eq!(s.rev(), rev, "the failed request did not commit");
    // Rebinding an existing name and creating parts still work.
    run(&mut s, "v0 = 42\np = box(v0, 1, 1)");
    assert!((s.part("p").unwrap().summary.bbox_max[0] - 42.0).abs() < 1e-9);
    // A reset frees the store.
    s.tx(agent_model::TxOp::Reset, None, None).unwrap();
    run(&mut s, "extra = 1");
}

#[test]
fn fused_export_stem_from_part_name_is_validated_before_commit() {
    let out = scratch("fused-stem");
    let mut c = Client::ready(BrepBackend::Faceted, Some(out.clone()));
    let long = "p".repeat(80);
    let (v, err) = c.eval(&format!("{long} = box(5, 5, 5)"));
    assert!(!err, "{}", text(&v));
    let rev = c.server.session().rev();
    let (v, is_error) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s(&format!("q = {long} | move(1, 0, 0)"))),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![
                    ("part", s(&long)),
                    ("format", s("stl")),
                ])]),
            ),
        ]),
    );
    assert!(is_error, "{}", text(&v));
    assert_eq!(
        get(&v, &["code"]).as_str(),
        Some("path_rejected"),
        "{}",
        text(&v)
    );
    assert_eq!(c.server.session().rev(), rev, "eval must not commit");
    assert!(c.server.session().part("q").is_none());
    // With an explicit valid name the same request succeeds.
    let (v, is_error) = c.tool(
        "eval",
        json_obj(vec![
            ("code", s(&format!("q = {long} | move(1, 0, 0)"))),
            (
                "out",
                JsonValue::Array(vec![json_obj(vec![
                    ("part", s(&long)),
                    ("format", s("stl")),
                    ("name", s("short")),
                ])]),
            ),
        ]),
    );
    assert!(!is_error, "{}", text(&v));
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn fused_export_root_must_exist_before_commit() {
    let base = scratch("fused-root");
    for root in [base.join("missing"), base.join("file.txt")] {
        if root.ends_with("file.txt") {
            std::fs::write(&root, b"x").unwrap();
        }
        let mut c = Client::ready(BrepBackend::Faceted, Some(root.clone()));
        let (v, is_error) = c.tool(
            "eval",
            json_obj(vec![
                ("code", s("p = box(5, 5, 5)")),
                (
                    "out",
                    JsonValue::Array(vec![json_obj(vec![("part", s("p")), ("format", s("stl"))])]),
                ),
            ]),
        );
        assert!(is_error, "{}: {}", root.display(), text(&v));
        assert_eq!(
            get(&v, &["code"]).as_str(),
            Some("path_rejected"),
            "{}",
            text(&v)
        );
        assert_eq!(
            c.server.session().rev(),
            0,
            "{}: eval must not commit",
            root.display()
        );
    }
    let _ = std::fs::remove_dir_all(&base);
}
