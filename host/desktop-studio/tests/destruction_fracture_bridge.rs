//! IW8-A: Destruction fracture <-> rigid-body / render / AssetDb bridge.
//!
//! Resolves a real impact impulse, runs the Griffith check, Voronoi-fractures
//! the slab, hands the chunks off transactionally, breaks overloaded welds,
//! simulates the debris in `rigid_body`, renders a preview PNG, writes a
//! checksummed report + manifest and publishes everything into `AssetDb`.

#[allow(dead_code)]
#[path = "../src/destruction_fracture_bridge.rs"]
mod destruction_fracture_bridge;

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};

use asset_db::{AssetDb, AssetKind, sha256_hex};
use destruction_fracture_bridge::{
    DestructionFractureError, DestructionFractureReport, DestructionFractureSpec, IMPACT_MARKER,
    MANIFEST_SCHEMA, MAX_FRAGMENTS, MAX_NAME_LEN, MAX_PREVIEW, MAX_STEPS, PREVIEW_BACKGROUND,
    PREVIEW_SEPARATOR, REPORT_SCHEMA, ROLES, URI_PREFIX, artifact_file_names, bridge_uri_prefix,
    chunk_color, run_destruction_fracture_bridge, validate_name,
};
use mediaio::limits::DecodeLimits;
use mediaio::png::decode_png;

// ------------------------------------------------------------------ helpers

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "forge-iw8a-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn run_spec(
    tag: &str,
    spec: &DestructionFractureSpec,
) -> (PathBuf, AssetDb, DestructionFractureReport) {
    let dir = scratch(tag);
    let mut db = AssetDb::new();
    let report = run_destruction_fracture_bridge(spec, &dir, &mut db)
        .unwrap_or_else(|e| panic!("{tag}: bridge failed: {e}"));
    (dir, db, report)
}

fn run_demo(tag: &str) -> (PathBuf, AssetDb, DestructionFractureReport) {
    run_spec(tag, &DestructionFractureSpec::demo("wall"))
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every file under `dir` (relative path -> bytes), sorted.
fn tree(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let rel: Vec<String> = path
                    .strip_prefix(dir)
                    .unwrap()
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                out.push((rel.join("/"), read(&path)));
            }
        }
    }
    out.sort();
    out
}

fn db_snapshot(db: &AssetDb, name: &str) -> Vec<(String, u64, String)> {
    artifact_file_names(name)
        .iter()
        .filter_map(|f| {
            db.get_by_uri(&format!("{}/{f}", bridge_uri_prefix(name)))
                .map(|r| (r.uri.clone(), r.version, sha256_hex(&r.payload)))
        })
        .collect()
}

fn no_staging_leftovers(dir: &Path) {
    let leftovers: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("staging"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

fn rel_close(a: f64, b: f64, tol: f64) -> bool {
    (a - b).abs() <= tol * a.abs().max(b.abs()).max(1.0)
}

// -------------------------------------------------------------- tiny JSON

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(BTreeMap<String, Json>),
}

impl Json {
    fn get(&self, key: &str) -> &Json {
        match self {
            Json::Obj(m) => m.get(key).unwrap_or_else(|| panic!("missing key {key}")),
            other => panic!("not an object: {other:?}"),
        }
    }
    fn arr(&self) -> &[Json] {
        match self {
            Json::Arr(v) => v,
            other => panic!("not an array: {other:?}"),
        }
    }
    fn num(&self) -> f64 {
        match self {
            Json::Num(n) => *n,
            other => panic!("not a number: {other:?}"),
        }
    }
    fn str(&self) -> &str {
        match self {
            Json::Str(s) => s,
            other => panic!("not a string: {other:?}"),
        }
    }
}

struct Parser<'a> {
    b: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn parse(text: &str) -> Json {
        let mut p = Parser {
            b: text.as_bytes(),
            i: 0,
        };
        let v = p.value();
        p.ws();
        assert_eq!(p.i, p.b.len(), "trailing bytes after JSON value");
        v
    }
    fn ws(&mut self) {
        while self.i < self.b.len() && self.b[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) {
        self.ws();
        assert_eq!(
            self.b.get(self.i),
            Some(&c),
            "expected {:?} at {}",
            c as char,
            self.i
        );
        self.i += 1;
    }
    fn lit(&mut self, s: &str, v: Json) -> Json {
        assert!(
            self.b[self.i..].starts_with(s.as_bytes()),
            "bad literal at {}",
            self.i
        );
        self.i += s.len();
        v
    }
    fn value(&mut self) -> Json {
        self.ws();
        match self.b[self.i] {
            b'{' => {
                self.i += 1;
                let mut m = BTreeMap::new();
                self.ws();
                if self.b[self.i] == b'}' {
                    self.i += 1;
                    return Json::Obj(m);
                }
                loop {
                    self.ws();
                    let Json::Str(k) = self.value() else {
                        panic!("object key must be a string")
                    };
                    self.eat(b':');
                    let v = self.value();
                    assert!(m.insert(k, v).is_none(), "duplicate key");
                    self.ws();
                    if self.b[self.i] == b',' {
                        self.i += 1;
                    } else {
                        self.eat(b'}');
                        return Json::Obj(m);
                    }
                }
            }
            b'[' => {
                self.i += 1;
                let mut v = Vec::new();
                self.ws();
                if self.b[self.i] == b']' {
                    self.i += 1;
                    return Json::Arr(v);
                }
                loop {
                    v.push(self.value());
                    self.ws();
                    if self.b[self.i] == b',' {
                        self.i += 1;
                    } else {
                        self.eat(b']');
                        return Json::Arr(v);
                    }
                }
            }
            b'"' => {
                self.i += 1;
                let mut s = String::new();
                loop {
                    let c = self.b[self.i];
                    self.i += 1;
                    match c {
                        b'"' => return Json::Str(s),
                        b'\\' => {
                            let e = self.b[self.i];
                            self.i += 1;
                            match e {
                                b'"' => s.push('"'),
                                b'\\' => s.push('\\'),
                                b'u' => {
                                    let hex =
                                        std::str::from_utf8(&self.b[self.i..self.i + 4]).unwrap();
                                    s.push(
                                        char::from_u32(u32::from_str_radix(hex, 16).unwrap())
                                            .unwrap(),
                                    );
                                    self.i += 4;
                                }
                                other => panic!("unsupported escape {}", other as char),
                            }
                        }
                        c => {
                            assert!(c >= 0x20, "raw control byte in string");
                            s.push(c as char);
                        }
                    }
                }
            }
            b't' => self.lit("true", Json::Bool(true)),
            b'f' => self.lit("false", Json::Bool(false)),
            b'n' => self.lit("null", Json::Null),
            _ => {
                let start = self.i;
                while self.i < self.b.len()
                    && matches!(
                        self.b[self.i],
                        b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
                    )
                {
                    self.i += 1;
                }
                let t = std::str::from_utf8(&self.b[start..self.i]).unwrap();
                Json::Num(t.parse().unwrap_or_else(|_| panic!("bad number {t:?}")))
            }
        }
    }
}

// --------------------------------------------------------------- happy path

#[test]
fn demo_writes_and_registers_all_artifacts() {
    let (dir, db, report) = run_demo("happy");
    assert_eq!(report.name, "wall");
    assert_eq!(report.out_dir, dir.join("wall"));
    assert_eq!(report.artifacts.len(), ROLES.len());
    let names = artifact_file_names("wall");
    let kinds = [AssetKind::Generic, AssetKind::Texture, AssetKind::Generic];
    for (((a, role), file), kind) in report.artifacts.iter().zip(ROLES).zip(&names).zip(kinds) {
        assert_eq!(a.role, role);
        assert_eq!(&a.file, file);
        assert_eq!(a.kind, kind);
        assert_eq!(a.path, dir.join("wall").join(file));
        assert_eq!(a.uri, format!("{URI_PREFIX}/wall/{file}"));
        let bytes = read(&a.path);
        assert_eq!(bytes.len(), a.byte_len);
        assert_eq!(sha256_hex(&bytes), a.sha256);
        let rec = db.get_by_uri(&a.uri).expect("registered");
        assert_eq!(rec.id, a.asset_id);
        assert_eq!(rec.kind, kind);
        assert_eq!(rec.payload.as_slice(), bytes.as_slice());
        assert_eq!(rec.metadata["role"], role);
        assert_eq!(rec.metadata["sha256"], a.sha256);
        assert_eq!(rec.metadata["source"], "destruction");
        assert_eq!(rec.metadata["bridge"], "wall");
    }
    // Only the three artifacts land in the job directory.
    let files: Vec<String> = tree(&dir).into_iter().map(|(p, _)| p).collect();
    let expected: Vec<String> = {
        let mut v: Vec<String> = names.iter().map(|f| format!("wall/{f}")).collect();
        v.sort();
        v
    };
    assert_eq!(files, expected);
    no_staging_leftovers(&dir);

    let id = |role: &str| report.artifact(role).unwrap().asset_id;
    assert_eq!(db.dependencies(id("preview")), vec![id("report")]);
    let manifest_deps: BTreeSet<_> = db.dependencies(id("manifest")).into_iter().collect();
    assert_eq!(manifest_deps, BTreeSet::from([id("report"), id("preview")]));
    assert!(db.dependencies(id("report")).is_empty());
    let dependents: BTreeSet<_> = db.dependents(id("report")).into_iter().collect();
    assert_eq!(dependents, BTreeSet::from([id("preview"), id("manifest")]));
}

#[test]
fn manifest_and_report_are_well_formed_and_checksummed() {
    let (_dir, _db, report) = run_demo("manifest");
    let manifest = Parser::parse(&report.manifest_json);
    assert_eq!(manifest.get("schema").str(), MANIFEST_SCHEMA);
    assert_eq!(manifest.get("name").str(), "wall");
    assert_eq!(manifest.get("fractured"), &Json::Bool(true));
    assert_eq!(manifest.get("chunks").num() as usize, report.chunks.len());
    let rows = manifest.get("artifacts").arr();
    assert_eq!(rows.len(), 2, "manifest lists the report and the preview");
    for (row, role) in rows.iter().zip(["report", "preview"]) {
        let a = report.artifact(role).unwrap();
        assert_eq!(row.get("role").str(), role);
        assert_eq!(row.get("file").str(), a.file);
        assert_eq!(row.get("kind").str(), a.kind.as_str());
        let bytes = read(&a.path);
        assert_eq!(row.get("bytes").num() as usize, bytes.len());
        assert_eq!(row.get("sha256").str(), sha256_hex(&bytes));
    }
    assert_eq!(
        read(&report.artifact("manifest").unwrap().path),
        report.manifest_json.as_bytes()
    );

    let json = Parser::parse(&report.report_json);
    assert_eq!(json.get("schema").str(), REPORT_SCHEMA);
    assert_eq!(json.get("chunks").arr().len(), report.chunks.len());
    assert_eq!(json.get("welds").arr().len(), report.welds.len());
    assert_eq!(json.get("islands").arr().len(), report.islands.len());
    assert_eq!(json.get("kinetic_energy").arr().len(), report.steps.len());
    let sim = json.get("simulation");
    assert_eq!(sim.get("steps").num() as u32, 360);
    assert_eq!(
        sim.get("settle_step").num() as u32,
        report.settle_step.unwrap()
    );
    assert_eq!(
        sim.get("rigid_joints").num() as usize,
        report.rigid_joint_count
    );
    for (row, c) in json.get("chunks").arr().iter().zip(&report.chunks) {
        assert!(rel_close(row.get("mass").num(), c.mass, 1e-6));
        assert_eq!(row.get("island").num() as usize, c.island);
    }
    assert!(!report.report_json.contains("NaN") && !report.report_json.contains("inf"));
    assert_eq!(
        read(&report.artifact("report").unwrap().path),
        report.report_json.as_bytes()
    );
}

// -------------------------------------------------------------- determinism

#[test]
fn repeated_runs_are_byte_identical() {
    let (dir_a, db_a, a) = run_demo("det-a");
    let (dir_b, db_b, b) = run_demo("det-b");
    assert_eq!(tree(&dir_a), tree(&dir_b));
    assert_eq!(a.report_json, b.report_json);
    assert_eq!(a.manifest_json, b.manifest_json);
    assert_eq!(a.chunks, b.chunks);
    assert_eq!(a.steps, b.steps);
    assert_eq!(db_snapshot(&db_a, "wall"), db_snapshot(&db_b, "wall"));
}

#[test]
fn rerun_into_same_dir_and_db_is_idempotent() {
    let (dir, mut db, first) = run_demo("rerun");
    let disk = tree(&dir);
    let second =
        run_destruction_fracture_bridge(&DestructionFractureSpec::demo("wall"), &dir, &mut db)
            .expect("rerun succeeds");
    assert_eq!(tree(&dir), disk);
    assert_eq!(first.report_json, second.report_json);
    for (a, b) in first.artifacts.iter().zip(&second.artifacts) {
        assert_eq!(a.asset_id, b.asset_id);
        assert_eq!(a.sha256, b.sha256);
    }
    no_staging_leftovers(&dir);
}

#[test]
fn different_seed_changes_the_fracture_pattern() {
    let mut spec = DestructionFractureSpec::demo("wall");
    spec.seed ^= 0xDEAD_BEEF;
    let (_d1, _db1, base) = run_demo("seed-a");
    let (_d2, _db2, other) = run_spec("seed-b", &spec);
    assert_ne!(base.fragments.seeds, other.fragments.seeds);
    assert_ne!(base.report_json, other.report_json);
    // Both still conserve mass exactly.
    assert!(other.mass_error <= 1e-9 && other.volume_error <= 1e-9);
}

// --------------------------------------------------- fracture invariants

#[test]
fn griffith_and_impact_invariants_hold() {
    let spec = DestructionFractureSpec::demo("wall");
    let (_dir, _db, r) = run_demo("griffith");
    let g = &r.griffith;
    // sigma = J / (dt * A), K = Y sigma sqrt(pi a), G = K^2 / E, a_c = (K_IC / (Y sigma))^2 / pi.
    let sigma = r.impact.normal_impulse / (spec.contact_duration * spec.contact_area);
    assert!(rel_close(g.applied_stress, sigma, 1e-12));
    assert!(rel_close(
        r.impact.contact_force,
        r.impact.normal_impulse / spec.contact_duration,
        1e-12
    ));
    let k = spec.geometry_factor * sigma * (PI * spec.crack_half_length).sqrt();
    assert!(rel_close(g.stress_intensity, k, 1e-12));
    assert!(rel_close(
        g.energy_release_rate,
        k * k / spec.youngs_modulus,
        1e-12
    ));
    let ratio = spec.fracture_toughness / (spec.geometry_factor * sigma);
    assert!(rel_close(
        g.critical_crack_length,
        ratio * ratio / PI,
        1e-12
    ));
    assert!(g.fractured && g.stress_intensity >= g.fracture_toughness);
    // Super-critical <=> the initial flaw exceeds the critical crack length.
    assert!(spec.crack_half_length >= g.critical_crack_length);

    // Impulse: positive, pushes the slab along -z, conserves linear momentum.
    assert!(r.impact.normal_impulse > 0.0);
    assert!(r.impact.slab_velocity[2] < 0.0);
    let p_before = [0.0, 0.0, -spec.impactor_mass * spec.impactor_speed];
    for k in 0..3 {
        let p_after = spec.impactor_mass * r.impact.impactor_velocity_after[k]
            + r.parent_mass * r.impact.slab_velocity[k];
        assert!(
            (p_after - p_before[k]).abs() <= 1e-9 * p_before[2].abs(),
            "axis {k}"
        );
    }
    let [hx, hy, hz] = spec.half_extents;
    assert!(rel_close(
        r.parent_mass,
        8.0 * hx * hy * hz * spec.density,
        1e-12
    ));
    assert!(rel_close(r.parent_volume, 8.0 * hx * hy * hz, 1e-12));
    assert!(r.impact.linear_momentum_error <= 1e-9 * p_before[2].abs());
}

#[test]
fn fragments_conserve_mass_volume_and_momentum() {
    let spec = DestructionFractureSpec::demo("wall");
    let (_dir, _db, r) = run_demo("conserve");
    assert_eq!(r.chunks.len(), spec.fragment_count);
    assert_eq!(r.fragments.seeds.len(), spec.fragment_count);
    let mass: f64 = r.chunks.iter().map(|c| c.mass).sum();
    let volume: f64 = r.chunks.iter().map(|c| c.volume).sum();
    assert!(
        rel_close(mass, r.parent_mass, 1e-9),
        "{mass} vs {}",
        r.parent_mass
    );
    assert!(rel_close(volume, r.parent_volume, 1e-9));
    assert!(r.mass_error <= 1e-9 && r.volume_error <= 1e-9);

    let (min, max) = spec.slab_bounds();
    let mut p = [0.0; 3];
    let mut first_moment = [0.0; 3];
    for c in &r.chunks {
        assert!(c.mass > 0.0 && c.volume > 0.0);
        assert!(rel_close(c.mass, c.volume * spec.density, 1e-9));
        assert!(c.vertex_count >= 4);
        for k in 0..3 {
            assert!(c.initial_com[k] > min[k] && c.initial_com[k] < max[k]);
            p[k] += c.mass * c.initial_velocity[k];
            first_moment[k] += c.mass * c.initial_com[k];
        }
    }
    // Chunk momentum equals the struck slab's momentum.
    for k in 0..3 {
        let expect = r.parent_mass * r.impact.slab_velocity[k];
        assert!(
            (p[k] - expect).abs() <= 1e-9 * r.parent_mass.max(1.0),
            "axis {k}"
        );
    }
    assert!(r.handoff_momentum_error <= 1e-9 * r.parent_mass);
    // Chunk centre of mass is the slab centre.
    let centre = [0.0, spec.ground_clearance + spec.half_extents[1], 0.0];
    for k in 0..3 {
        assert!(
            (first_moment[k] / mass - centre[k]).abs() < 1e-9,
            "axis {k}"
        );
    }
    // Seeds: distinct, inside the slab, on the mid-plane.
    let seeds = &r.fragments.seeds;
    for (i, s) in seeds.iter().enumerate() {
        assert_eq!(s[2], 0.0);
        assert!(s[0] > min[0] && s[0] < max[0] && s[1] > min[1] && s[1] < max[1]);
        for t in &seeds[i + 1..] {
            assert!(((s[0] - t[0]).powi(2) + (s[1] - t[1]).powi(2)).sqrt() > 1e-3);
        }
    }
    // Ids are unique; every seed produced exactly one chunk.
    let ids: BTreeSet<u64> = r.chunks.iter().map(|c| c.body_id).collect();
    assert_eq!(ids.len(), r.chunks.len());
    let seed_ids: BTreeSet<u32> = r.chunks.iter().map(|c| c.seed_id).collect();
    assert_eq!(seed_ids, (0..spec.fragment_count as u32).collect());
}

#[test]
fn welds_break_exactly_over_threshold_and_islands_partition_chunks() {
    let spec = DestructionFractureSpec::demo("wall");
    let (_dir, _db, r) = run_demo("welds");
    assert!(!r.welds.is_empty());
    let broken = r.welds.iter().filter(|w| w.broken).count();
    let intact = r.welds.len() - broken;
    assert!(
        broken > 0 && intact > 0,
        "demo should mix broken ({broken}) and intact ({intact}) welds"
    );
    let contact = r.impact.contact_point;
    let mut pairs = BTreeSet::new();
    for w in &r.welds {
        assert!(w.chunk_a < w.chunk_b && w.chunk_b < r.chunks.len());
        assert!(pairs.insert((w.chunk_a, w.chunk_b)), "duplicate weld");
        let over = w.load_force >= spec.weld_force_threshold
            || w.load_torque >= spec.weld_torque_threshold;
        assert_eq!(w.broken, over, "weld {}-{}", w.chunk_a, w.chunk_b);
        let d = (0..3)
            .map(|k| (w.face_centroid[k] - contact[k]).powi(2))
            .sum::<f64>()
            .sqrt();
        let expect = r.impact.contact_force * (-d / spec.load_decay_length).exp();
        assert!(rel_close(w.load_force, expect, 1e-12));
        if !w.broken {
            assert_eq!(r.chunks[w.chunk_a].island, r.chunks[w.chunk_b].island);
        }
    }
    assert_eq!(r.rigid_joint_count, 3 * intact);

    // Islands partition the chunks; masses add up.
    let mut seen = BTreeSet::new();
    for (k, island) in r.islands.iter().enumerate() {
        let mut m = 0.0;
        for &c in &island.chunks {
            assert!(seen.insert(c), "chunk {c} in two islands");
            assert_eq!(r.chunks[c].island, k);
            m += r.chunks[c].mass;
        }
        assert!(rel_close(island.mass, m, 1e-12));
    }
    assert_eq!(seen.len(), r.chunks.len());
    // A spanning forest over the intact welds: islands >= chunks - intact.
    assert!(r.islands.len() >= r.chunks.len() - intact);
}

#[test]
fn unbreakable_and_fragile_welds_bound_the_island_count() {
    let mut strong = DestructionFractureSpec::demo("strong");
    strong.weld_force_threshold = 1.0e12;
    strong.weld_torque_threshold = 1.0e12;
    let (_d1, _db1, s) = run_spec("strong", &strong);
    assert!(s.welds.iter().all(|w| !w.broken));
    assert_eq!(s.islands.len(), 1, "every chunk stays welded");
    assert_eq!(s.rigid_joint_count, 3 * s.welds.len());

    let mut fragile = DestructionFractureSpec::demo("fragile");
    fragile.weld_force_threshold = 1.0;
    fragile.weld_torque_threshold = 1.0e-3;
    let (_d2, _db2, f) = run_spec("fragile", &fragile);
    assert!(f.welds.iter().all(|w| w.broken));
    assert_eq!(f.islands.len(), f.chunks.len());
    assert_eq!(f.rigid_joint_count, 0);
    // Same seeds and geometry, only the weld outcome differs.
    assert_eq!(s.fragments.seeds, f.fragments.seeds);
    assert_eq!(s.welds.len(), f.welds.len());
}

#[test]
fn subcritical_impact_leaves_one_intact_chunk() {
    let mut spec = DestructionFractureSpec::demo("tap");
    spec.impactor_speed = 0.05;
    let (_dir, db, r) = run_spec("subcritical", &spec);
    assert!(!r.griffith.fractured);
    assert!(r.griffith.stress_intensity < r.griffith.fracture_toughness);
    assert_eq!(r.chunks.len(), 1);
    assert!(r.welds.is_empty());
    assert_eq!(r.islands.len(), 1);
    assert_eq!(r.rigid_joint_count, 0);
    assert!(rel_close(r.chunks[0].mass, r.parent_mass, 1e-12));
    assert!(rel_close(r.chunks[0].volume, r.parent_volume, 1e-12));
    let manifest = Parser::parse(&r.manifest_json);
    assert_eq!(manifest.get("fractured"), &Json::Bool(false));
    assert_eq!(db_snapshot(&db, "tap").len(), 3);
}

// --------------------------------------------------------- debris simulation

#[test]
fn debris_settles_on_the_ground_and_dissipates_energy() {
    let spec = DestructionFractureSpec::demo("wall");
    let (_dir, _db, r) = run_demo("debris");
    assert_eq!(r.steps.len(), spec.steps as usize);
    for (i, s) in r.steps.iter().enumerate() {
        assert_eq!(s.step as usize, i + 1);
        assert!(s.kinetic_energy >= 0.0 && s.kinetic_energy.is_finite());
    }
    // Hand-off kinetic energy matches the chunks' translational + spin energy input.
    let ke_lin: f64 = r
        .chunks
        .iter()
        .map(|c| 0.5 * c.mass * c.initial_velocity.iter().map(|v| v * v).sum::<f64>())
        .sum();
    assert!(r.initial_kinetic_energy >= ke_lin * (1.0 - 1e-9));
    // Gravity can convert potential into kinetic energy, but the solver must
    // never create mechanical energy.
    assert!(
        r.max_mechanical_energy <= r.initial_mechanical_energy * (1.0 + 1e-9),
        "{} > {}",
        r.max_mechanical_energy,
        r.initial_mechanical_energy
    );
    let last = r.steps.last().unwrap();
    assert!(last.mechanical_energy < 0.5 * r.initial_mechanical_energy);
    assert!(r.final_kinetic_energy < 0.01 * r.max_kinetic_energy);

    // Settles within the run and stays settled.
    let settle = r.settle_step.expect("debris settles");
    assert!(r.settled());
    assert!(settle < spec.steps);
    for s in r.steps.iter().filter(|s| s.step >= settle) {
        assert!(s.max_speed < spec.settle_speed && s.max_angular_speed < spec.settle_angular_speed);
    }
    let before = r.steps.iter().find(|s| s.step == settle - 1).unwrap();
    assert!(
        before.max_speed >= spec.settle_speed
            || before.max_angular_speed >= spec.settle_angular_speed
    );

    // Bounding extents: debris collapsed onto the ground, pushed along -z,
    // never tunnelled through the floor, and the swept box covers everything.
    let (lo0, hi0) = r.initial_aabb;
    let (lo1, hi1) = r.final_aabb;
    let (slo, shi) = r.swept_aabb;
    assert!(
        hi1[1] < 0.5 * hi0[1],
        "debris collapsed ({} vs {})",
        hi1[1],
        hi0[1]
    );
    assert!(
        lo1[1] > -0.01,
        "debris sank through the ground ({})",
        lo1[1]
    );
    assert!(slo[1] > -0.05);
    assert!(lo1[2] < lo0[2], "debris thrown along the impact direction");
    for k in 0..3 {
        assert!(slo[k] <= lo0[k].min(lo1[k]) && shi[k] >= hi0[k].max(hi1[k]));
        for s in &r.steps {
            assert!(slo[k] <= s.aabb_min[k] && shi[k] >= s.aabb_max[k]);
        }
    }
    for c in &r.chunks {
        assert!(c.final_position[1] > 0.0 && c.final_position[1] < hi0[1]);
    }
}

// ------------------------------------------------------------------ preview

#[test]
fn preview_png_shows_every_chunk_and_the_impact_marker() {
    let (_dir, _db, r) = run_demo("preview");
    let png = read(&r.artifact("preview").unwrap().path);
    let img = decode_png(&png, &DecodeLimits::standard_4k()).expect("valid PNG");
    assert_eq!((img.width, img.height), (512, 256));
    assert_eq!(r.preview_size, (512, 256));
    assert_eq!(img.channels, 4);
    let half = img.width / 2;
    let px = |x: u32, y: u32| {
        let i = (y as usize * img.width as usize + x as usize) * 4;
        assert_eq!(img.data[i + 3], 255);
        [img.data[i], img.data[i + 1], img.data[i + 2]]
    };
    let fills: Vec<[u8; 3]> = (0..r.chunks.len()).map(chunk_color).collect();
    let fill_set: BTreeSet<[u8; 3]> = fills.iter().copied().collect();
    assert_eq!(fill_set.len(), fills.len(), "chunk colours are distinct");
    let edges: BTreeSet<[u8; 3]> = fills
        .iter()
        .map(|c| [c[0] / 2, c[1] / 2, c[2] / 2])
        .collect();

    let mut left = BTreeMap::<[u8; 3], usize>::new();
    let mut right = BTreeMap::<[u8; 3], usize>::new();
    for y in 0..img.height {
        assert_eq!(px(half, y), PREVIEW_SEPARATOR);
        for x in 0..img.width {
            if x == half {
                continue;
            }
            let c = px(x, y);
            assert!(
                c == PREVIEW_BACKGROUND
                    || c == IMPACT_MARKER
                    || fill_set.contains(&c)
                    || edges.contains(&c),
                "unexpected colour {c:?} at ({x}, {y})"
            );
            let side = if x < half { &mut left } else { &mut right };
            *side.entry(c).or_default() += 1;
        }
    }
    // Front view: the mid-plane Voronoi cells tile the slab, so every chunk shows.
    for (i, f) in fills.iter().enumerate() {
        assert!(
            left.get(f).copied().unwrap_or(0) > 20,
            "chunk {i} missing from front view"
        );
    }
    assert!(left.get(&IMPACT_MARKER).copied().unwrap_or(0) >= 9);
    assert!(!right.contains_key(&IMPACT_MARKER));
    // Top view: the debris is drawn.
    let debris: usize = fills
        .iter()
        .map(|f| right.get(f).copied().unwrap_or(0))
        .sum();
    assert!(debris > 200, "debris pixels {debris}");
}

// --------------------------------------------------------- fail-closed specs

fn expect_invalid(tag: &str, mutate: impl FnOnce(&mut DestructionFractureSpec)) {
    let dir = scratch(tag);
    let mut spec = DestructionFractureSpec::demo("wall");
    mutate(&mut spec);
    let mut db = AssetDb::new();
    let err = run_destruction_fracture_bridge(&spec, &dir, &mut db).unwrap_err();
    assert!(
        matches!(err, DestructionFractureError::InvalidSpec(_)),
        "{tag}: expected InvalidSpec, got {err}"
    );
    assert_eq!(db.records().count(), 0, "{tag}: db touched");
    assert!(tree(&dir).is_empty(), "{tag}: files written");
}

#[test]
fn non_finite_values_are_rejected() {
    expect_invalid("nan-extent", |s| s.half_extents[0] = f64::NAN);
    expect_invalid("inf-extent", |s| s.half_extents[2] = f64::INFINITY);
    expect_invalid("nan-density", |s| s.density = f64::NAN);
    expect_invalid("nan-speed", |s| s.impactor_speed = f64::NAN);
    expect_invalid("inf-mass", |s| s.impactor_mass = f64::INFINITY);
    expect_invalid("nan-uv", |s| s.impact_uv[1] = f64::NAN);
    expect_invalid("nan-toughness", |s| s.fracture_toughness = f64::NAN);
    expect_invalid("nan-crack", |s| s.crack_half_length = f64::NAN);
    expect_invalid("ninf-clearance", |s| s.ground_clearance = f64::NEG_INFINITY);
    expect_invalid("nan-dt", |s| s.dt = f64::NAN);
    expect_invalid("nan-weld", |s| s.weld_force_threshold = f64::NAN);
    expect_invalid("nan-decay", |s| s.load_decay_length = f64::NAN);
    expect_invalid("nan-settle", |s| s.settle_speed = f64::NAN);
    expect_invalid("nan-scale", |s| s.fragment_scale = f64::NAN);
    expect_invalid("nan-restitution", |s| s.restitution = f64::NAN);
}

#[test]
fn out_of_range_dimensions_and_counts_are_rejected() {
    expect_invalid("tiny-extent", |s| s.half_extents[1] = 0.01);
    expect_invalid("huge-extent", |s| s.half_extents[0] = 11.0);
    expect_invalid("neg-extent", |s| s.half_extents[2] = -0.1);
    expect_invalid("neg-clearance", |s| s.ground_clearance = -0.001);
    expect_invalid("low-density", |s| s.density = 10.0);
    expect_invalid("one-fragment", |s| s.fragment_count = 1);
    expect_invalid("many-fragments", |s| s.fragment_count = MAX_FRAGMENTS + 1);
    expect_invalid("uv-edge", |s| s.impact_uv[0] = 0.95);
    expect_invalid("zero-speed", |s| s.impactor_speed = 0.0);
    expect_invalid("restitution", |s| s.restitution = 1.5);
    expect_invalid("neg-friction", |s| s.friction = -0.1);
    expect_invalid("zero-duration", |s| s.contact_duration = 0.0);
    expect_invalid("zero-area", |s| s.contact_area = 0.0);
    expect_invalid("zero-steps", |s| s.steps = 0);
    expect_invalid("many-steps", |s| s.steps = MAX_STEPS + 1);
    expect_invalid("big-dt", |s| s.dt = 0.1);
    expect_invalid("odd-width", |s| s.preview_width = 511);
    expect_invalid("small-preview", |s| s.preview_height = 32);
    expect_invalid("large-preview", |s| s.preview_width = MAX_PREVIEW + 2);
    expect_invalid("zero-torque", |s| s.weld_torque_threshold = 0.0);
    expect_invalid("heavy-slab", |s| {
        s.half_extents = [10.0, 10.0, 10.0];
        s.density = 50_000.0;
    });
}

#[test]
fn unsafe_names_are_rejected() {
    for name in [
        "",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "con",
        "LPT1",
        "-flag",
        "has space",
        "dot.name",
        "tab\tname",
        "ünïcode",
    ] {
        assert!(validate_name(name).is_err(), "{name:?} accepted");
        let owned = name.to_string();
        expect_invalid(&format!("name-{}", name.len()), move |s| s.name = owned);
    }
    let long = "a".repeat(MAX_NAME_LEN + 1);
    assert!(validate_name(&long).is_err());
    assert!(validate_name(&"a".repeat(MAX_NAME_LEN)).is_ok());
    assert!(validate_name("wall_01-B").is_ok());
}

#[test]
fn out_dir_with_parent_components_is_rejected() {
    let dir = scratch("dotdot");
    let mut db = AssetDb::new();
    let sneaky = dir.join("sub").join("..").join("..").join("escape");
    let err =
        run_destruction_fracture_bridge(&DestructionFractureSpec::demo("wall"), &sneaky, &mut db)
            .unwrap_err();
    assert!(
        matches!(err, DestructionFractureError::InvalidSpec(_)),
        "{err}"
    );
    assert!(err.to_string().contains(".."), "{err}");
    let ctl = dir.join("bad\u{7}dir");
    let err =
        run_destruction_fracture_bridge(&DestructionFractureSpec::demo("wall"), &ctl, &mut db)
            .unwrap_err();
    assert!(
        matches!(err, DestructionFractureError::InvalidSpec(_)),
        "{err}"
    );
    assert_eq!(db.records().count(), 0);
    assert!(tree(&dir).is_empty());
    assert!(!dir.parent().unwrap().join("escape").exists());
}

#[test]
fn nested_and_trailing_separator_out_dirs_are_accepted() {
    let dir = scratch("nested");
    let mut db = AssetDb::new();
    // Per-segment joins keep this valid on Windows verbatim paths too.
    let nested = dir.join("a").join("b").join("");
    let r =
        run_destruction_fracture_bridge(&DestructionFractureSpec::demo("wall"), &nested, &mut db)
            .expect("nested out dir");
    assert_eq!(r.out_dir, dir.join("a").join("b").join("wall"));
    for a in &r.artifacts {
        assert!(a.path.is_file());
    }
}

#[test]
fn colliding_non_file_target_rolls_back_without_touching_db() {
    let (dir, mut db, _first) = run_demo("collide");
    let before_db = db_snapshot(&db, "wall");
    // Replace the preview with a directory: the overwrite must refuse and
    // keep the other previous artifacts intact.
    let png = dir.join("wall").join(&artifact_file_names("wall")[1]);
    std::fs::remove_file(&png).unwrap();
    std::fs::create_dir(&png).unwrap();
    let disk_before = tree(&dir);
    let mut spec = DestructionFractureSpec::demo("wall");
    spec.seed += 1;
    let err = run_destruction_fracture_bridge(&spec, &dir, &mut db).unwrap_err();
    assert!(matches!(err, DestructionFractureError::Io { .. }), "{err}");
    assert_eq!(db_snapshot(&db, "wall"), before_db);
    assert_eq!(tree(&dir), disk_before);
    no_staging_leftovers(&dir);
}

#[test]
fn out_dir_that_is_a_file_is_refused() {
    let dir = scratch("file-out");
    let file = dir.join("plain.txt");
    std::fs::write(&file, b"x").unwrap();
    let mut db = AssetDb::new();
    let err =
        run_destruction_fracture_bridge(&DestructionFractureSpec::demo("wall"), &file, &mut db)
            .unwrap_err();
    assert!(matches!(err, DestructionFractureError::Io { .. }), "{err}");
    assert_eq!(db.records().count(), 0);
    assert_eq!(read(&file), b"x");
}

#[cfg(unix)]
mod symlinks {
    use super::*;
    use std::os::unix::fs::symlink;

    fn assert_refused(err: &DestructionFractureError) {
        assert!(matches!(err, DestructionFractureError::Io { .. }), "{err}");
        assert!(err.to_string().contains("symbolic link"), "{err}");
    }

    #[test]
    fn symlinked_out_dir_is_refused() {
        let dir = scratch("sym-out");
        let target = dir.join("real");
        std::fs::create_dir(&target).unwrap();
        let link = dir.join("link");
        symlink(&target, &link).unwrap();
        let mut db = AssetDb::new();
        for path in [link.clone(), link.join(""), link.join(".")] {
            let err = run_destruction_fracture_bridge(
                &DestructionFractureSpec::demo("wall"),
                &path,
                &mut db,
            )
            .unwrap_err();
            assert_refused(&err);
        }
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        assert!(db_snapshot(&db, "wall").is_empty());
    }

    #[test]
    fn symlinked_ancestor_is_refused() {
        let dir = scratch("sym-anc");
        let target = dir.join("real");
        std::fs::create_dir(&target).unwrap();
        let link = dir.join("link");
        symlink(&target, &link).unwrap();
        let mut db = AssetDb::new();
        let out = link.join("new_sub").join("deeper");
        let err =
            run_destruction_fracture_bridge(&DestructionFractureSpec::demo("wall"), &out, &mut db)
                .unwrap_err();
        assert_refused(&err);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        assert!(db_snapshot(&db, "wall").is_empty());
    }

    #[test]
    fn symlinked_job_dir_is_refused() {
        let dir = scratch("sym-job");
        let target = dir.join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        let out = dir.join("out");
        std::fs::create_dir(&out).unwrap();
        symlink(&target, out.join("wall")).unwrap();
        let mut db = AssetDb::new();
        let err =
            run_destruction_fracture_bridge(&DestructionFractureSpec::demo("wall"), &out, &mut db)
                .unwrap_err();
        assert_refused(&err);
        assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
        assert!(db_snapshot(&db, "wall").is_empty());
    }

    #[test]
    fn symlinked_artifact_target_is_refused() {
        let (dir, mut db, _) = run_demo("sym-file");
        let before_db = db_snapshot(&db, "wall");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep me").unwrap();
        let manifest = dir.join("wall").join(&artifact_file_names("wall")[2]);
        std::fs::remove_file(&manifest).unwrap();
        symlink(&victim, &manifest).unwrap();
        let err =
            run_destruction_fracture_bridge(&DestructionFractureSpec::demo("wall"), &dir, &mut db)
                .unwrap_err();
        assert_refused(&err);
        assert_eq!(read(&victim), b"keep me");
        assert_eq!(db_snapshot(&db, "wall"), before_db);
        no_staging_leftovers(&dir);
    }
}
