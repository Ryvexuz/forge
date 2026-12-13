use texture_author::*;

fn quad(mesh: &mut MeshSurface, id: u32, high: bool, x0: f64, x1: f64, u0: f64, u1: f64) {
    let idx = mesh.vertices.len();
    let sign = (u1 - u0).signum();
    for (x, y, u, v) in [
        (x0, -0.4, u0, 2.),
        (x1, -0.4, u1, 2.),
        (x1, 0.4, u1, 14.),
        (x0, 0.4, u0, 14.),
    ] {
        let z = if high { 0.02 + 0.2 * x - 0.25 * y } else { 0. };
        let normal = if high {
            Vec3::new(-0.2, 0.25, 1.)
        } else {
            Vec3::new(0., 0., 1.)
        };
        mesh.vertices.push(MeshVertex {
            pos: Vec3::new(x, y, z),
            normal,
            tangent: Vec3::new(sign, 0., if high { 0.2 } else { 0. }),
            bitangent_sign: sign,
            uv: Vec2::new(u / 32., v / 16.),
        });
    }
    for indices in [[idx, idx + 1, idx + 2], [idx, idx + 2, idx + 3]] {
        mesh.triangles.push(MeshTriangle {
            indices,
            island_id: id,
            material_id: id + 10,
        });
    }
}
fn meshes() -> (MeshSurface, MeshSurface, BakeOptions) {
    let mut low = MeshSurface {
        vertices: vec![],
        triangles: vec![],
    };
    let mut high = low.clone();
    quad(&mut low, 1, false, -0.4, 0., 2., 14.);
    quad(&mut low, 2, false, 0., 0.4, 30., 18.);
    quad(&mut high, 3, true, -0.4, 0.4, 2., 30.);
    let opts = BakeOptions {
        width: 32,
        height: 16,
        max_dim: 32,
        padding_px: 1,
        cage_distance: 0.25,
        ao_samples: 8,
        ao_radius: 0.5,
        compute_ao: false,
        compute_curvature: false,
        compute_thickness: false,
        curvature_step: 0.01,
    };
    (low, high, opts)
}
fn fixture() -> (BakeResult, FlattenedPbrMap) {
    let (low, high, opts) = meshes();
    let mut bake = bake_high_to_low(&low, &high, &opts).unwrap();
    assert_eq!(bake.hit_mask.iter().filter(|&&x| x).count(), 288);
    for i in 0..32 * 16 {
        bake.curvature[i] = if i % 32 < 16 { 0.25 } else { 0.75 };
        bake.ao[i] = if i / 32 < 8 { 0.625 } else { 0.875 };
    }
    let mut stack = MaterialStack::new(32, 16, 4, 32).unwrap();
    stack
        .push_layer(PbrLayer::solid("metal", 32, 16, [0.18, 0.05, 0.75, 1.], 0.65, 0.1).unwrap())
        .unwrap();
    let wear = SmartWearParams {
        edge_curvature_gain: 1.,
        cavity_ao_gain: 1.,
        wear_albedo: [0.9, 0.75, 0.12],
        wear_roughness: 0.15,
        wear_metallic: 0.85,
        cavity_albedo: [0.02, 0.08, 0.2],
        cavity_roughness: 0.95,
    };
    stack
        .add_smart_wear_layer(
            "scratches",
            &bake.curvature,
            &bake.ao,
            &bake.island_ids,
            &wear,
        )
        .unwrap();
    (bake, stack.flatten())
}

// The right-hand UV island is flipped horizontally. Its tangent is -X and
// handedness is negative, so both islands reconstruct the same +Y direction.
#[test]
fn mirrored_normals_cover_both_sides_of_the_seam() {
    let (low, high, opts) = meshes();
    let result = bake_high_to_low(&low, &high, &opts).unwrap();
    let mut count = [0; 2];
    let mut seam = [0; 2];
    let mut peak = 0.0_f64;
    for i in 0_usize..32 * 16 {
        let (x, y) = (i % 32, i / 32);
        let u = x % 16;
        let island = x / 16;
        let border_distance = u.abs_diff(u.clamp(2, 13)) + y.abs_diff(y.clamp(2, 13));
        assert_eq!(result.hit_mask[i], border_distance == 0);
        let [r, g, b, a] = result.tangent_normals_rgba8[i];
        if border_distance > 1 {
            assert_eq!((result.island_ids[i], a), (0, 0));
            continue;
        }
        assert_eq!(
            (result.island_ids[i], result.material_ids[i], a),
            (island as u32 + 1, 13, 255)
        );
        let [mut nx, ny, nz] = [r, g, b].map(|x| f64::from(x) - 127.5);
        if island == 1 {
            nx = -nx;
        }
        let n = Vec3::new(nx, ny, nz);
        let expected = Vec3::new(-0.2, 0.25, 1.);
        let angle = (expected.dot(n) / (n.length() * expected.length()))
            .clamp(-1., 1.)
            .acos()
            .to_degrees();
        assert!(angle <= 2., "{x},{y}: {angle} degrees");
        peak = peak.max(angle);
        if result.hit_mask[i] {
            count[island] += 1;
            if u == 13 {
                seam[island] += 1;
            }
        }
    }
    assert_eq!(count, [144, 144]);
    assert_eq!(seam, [12, 12]);
    println!("covered={count:?} seam={seam:?} peak_deg={peak}");
}

#[test]
fn rejects_empty_uv_coverage_and_missed_cage() {
    let (mut low, high, mut opts) = meshes();
    opts.cage_distance = 0.001;
    assert_eq!(
        bake_high_to_low(&low, &high, &opts),
        Err(BakeError::UnmatchedLowTexels)
    );
    for v in &mut low.vertices {
        v.uv.x += 2.;
    }
    assert_eq!(
        bake_high_to_low(&low, &high, &opts),
        Err(BakeError::UnmatchedLowTexels)
    );
}

fn scratch(label: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wear-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&path).unwrap();
    path
}

#[test]
fn export_rejects_truncated_and_nonfinite_channels_before_writing() {
    let (mut bake, mut flat) = fixture();
    let path = scratch("bad").join("rejected");
    let last = flat.roughness.pop().unwrap();
    assert!(export_wear_bundle(&path, "test", &flat, &bake).is_err());
    flat.roughness.push(last);
    bake.ao[0] = f32::NAN;
    assert!(export_wear_bundle(&path, "test", &flat, &bake).is_err());
    assert!(!path.exists());
}

#[test]
fn bundle_marks_transfer_and_preserves_identifier() {
    let (bake, flat) = fixture();
    let path = scratch("ok");
    let id = "export \"left\" \\ right\n🎨";
    export_wear_bundle(&path, id, &flat, &bake).unwrap();
    let manifest = std::fs::read_to_string(path.join("material_manifest.json")).unwrap();
    let parsed = foundation::json::parse_json(&manifest).unwrap();
    assert_eq!(parsed.get("run_id").unwrap().as_str(), Some(id));
    for (file, tag) in [
        ("albedo.png", b"sRGB"),
        ("normal.png", b"gAMA"),
        ("orm.png", b"gAMA"),
    ] {
        let png = std::fs::read(path.join(file)).unwrap();
        assert!(png.windows(4).any(|chunk| chunk == tag), "{file}");
    }
}

#[test]
fn linear_data_cannot_masquerade_as_albedo_with_a_recomputed_checksum() {
    use texture_author::export::decode_wear_bundle;
    let (bake, flat) = fixture();
    let path = scratch("bad-profile");
    let hashes = export_wear_bundle(&path, "profiles", &flat, &bake).unwrap();
    let manifest = std::fs::read_to_string(path.join("material_manifest.json")).unwrap();
    let read = |file| std::fs::read(path.join(file)).unwrap();
    let (base, orm, normal) = (read("albedo.png"), read("orm.png"), read("normal.png"));
    let maps = decode_wear_bundle(&manifest, &base, &orm, &normal).unwrap();
    assert_eq!(maps.normal, bake.tangent_normals_rgba8.as_flattened());
    let forged = manifest.replace(
        &format!("{:016x}", hashes.albedo_hash),
        &format!("{:016x}", hashes.orm_hash),
    );
    assert!(matches!(
        decode_wear_bundle(&forged, &orm, &orm, &normal),
        Err(ExportError::InvalidBundle("unexpected PNG color space"))
    ));
}
