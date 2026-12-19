use color::icc::{
    D50_WHITE, IccError, IccMatrixProfile, RenderingIntent, builtin_display_p3_icc,
    builtin_srgb_icc, encode_icc_profile, parse_icc_profile, transform_rgb_icc,
};
use color::icc_transform::{
    D60_WHITE, D65_WHITE, IccTransform, bradford_cat_matrix, builtin_acescg_chad,
    builtin_acescg_icc, builtin_adobe_rgb_icc, builtin_d65_to_d50_chad, builtin_rec2020_icc,
    encode_icc_profile_with_chad, parse_icc_chad,
};

type M3 = [[f64; 3]; 3];

fn mat_mul(a: M3, b: M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = (0..3).map(|k| a[r][k] * b[k][c]).sum();
        }
    }
    out
}

fn mul_vec(m: M3, v: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

fn assert_mat_close(a: M3, b: M3, tol: f64, what: &str) {
    for r in 0..3 {
        for c in 0..3 {
            let d = (a[r][c] - b[r][c]).abs();
            assert!(
                d < tol,
                "{what}: [{r}][{c}] {} vs {} (diff {d:e})",
                a[r][c],
                b[r][c]
            );
        }
    }
}

fn assert_vec_close(a: [f64; 3], b: [f64; 3], tol: f64, what: &str) {
    for i in 0..3 {
        let d = (a[i] - b[i]).abs();
        assert!(d < tol, "{what}: [{i}] {} vs {} (diff {d:e})", a[i], b[i]);
    }
}

const IDENTITY: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

fn find_tag(bytes: &[u8], sig: &[u8; 4]) -> (usize, usize, usize) {
    let count = u32::from_be_bytes(bytes[128..132].try_into().unwrap()) as usize;
    for i in 0..count {
        let e = 132 + i * 12;
        if &bytes[e..e + 4] == sig {
            let off = u32::from_be_bytes(bytes[e + 4..e + 8].try_into().unwrap()) as usize;
            let size = u32::from_be_bytes(bytes[e + 8..e + 12].try_into().unwrap()) as usize;
            return (e, off, size);
        }
    }
    panic!("tag {sig:?} not found");
}

#[test]
fn chad_tag_roundtrip_and_bounds_rejection() {
    let srgb = builtin_srgb_icc();
    let chad = builtin_d65_to_d50_chad();
    let bytes = encode_icc_profile_with_chad(&srgb, Some(chad)).expect("encode with chad");

    // Header: ICC v4.3, 8 tags, declared size equals buffer size.
    assert_eq!(&bytes[8..12], &[4, 0x30, 0, 0]);
    assert_eq!(u32::from_be_bytes(bytes[128..132].try_into().unwrap()), 8);
    assert_eq!(
        u32::from_be_bytes(bytes[0..4].try_into().unwrap()) as usize,
        bytes.len()
    );
    let (_, chad_off, chad_size) = find_tag(&bytes, b"chad");
    assert_eq!(chad_size, 44);
    assert_eq!(&bytes[chad_off..chad_off + 4], b"sf32");

    let parsed = parse_icc_chad(&bytes)
        .expect("parse")
        .expect("chad present");
    assert_mat_close(parsed, chad, 2e-5, "chad quantization");

    // The rest of the profile is untouched by the extra tag.
    let profile = parse_icc_profile(&bytes).expect("profile still parses");
    let plain = parse_icc_profile(&encode_icc_profile(&srgb)).expect("plain parses");
    assert_eq!(profile, plain);

    // None delegates exactly to encode_icc_profile; absent chad -> Ok(None).
    let no_chad = encode_icc_profile_with_chad(&srgb, None).expect("encode without chad");
    assert_eq!(no_chad, encode_icc_profile(&srgb));
    assert_eq!(parse_icc_chad(&no_chad), Ok(None));

    // Truncated / empty buffers.
    assert_eq!(parse_icc_chad(&[]), Err(IccError::TruncatedOrEmpty));
    assert_eq!(
        parse_icc_chad(&bytes[..100]),
        Err(IccError::TruncatedOrEmpty)
    );
    // Declared size larger than buffer.
    assert_eq!(
        parse_icc_chad(&bytes[..bytes.len() - 4]),
        Err(IccError::TruncatedOrEmpty)
    );
    // Oversized.
    assert_eq!(
        parse_icc_chad(&vec![0_u8; color::icc::MAX_ICC_BYTES + 1]),
        Err(IccError::OversizedProfile)
    );

    // Wrong signature.
    let mut bad_magic = bytes.clone();
    bad_magic[36..40].copy_from_slice(b"nope");
    assert_eq!(parse_icc_chad(&bad_magic), Err(IccError::BadMagic));

    // Excessive tag count.
    let mut many_tags = bytes.clone();
    many_tags[128..132].copy_from_slice(&5000_u32.to_be_bytes());
    assert!(matches!(
        parse_icc_chad(&many_tags),
        Err(IccError::MalformedTag(_))
    ));

    // Tag span overflow / out-of-buffer.
    let (entry, _, _) = find_tag(&bytes, b"chad");
    let mut span = bytes.clone();
    span[entry + 4..entry + 8].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(matches!(
        parse_icc_chad(&span),
        Err(IccError::MalformedTag(_))
    ));

    // chad payload shorter than 44 bytes.
    let mut short = bytes.clone();
    short[entry + 8..entry + 12].copy_from_slice(&40_u32.to_be_bytes());
    assert!(matches!(
        parse_icc_chad(&short),
        Err(IccError::MalformedTag(_))
    ));

    // Wrong chad tag type.
    let mut wrong_type = bytes.clone();
    wrong_type[chad_off..chad_off + 4].copy_from_slice(b"XYZ ");
    assert!(matches!(
        parse_icc_chad(&wrong_type),
        Err(IccError::MalformedTag(_))
    ));

    // Encoder rejects non-finite and out-of-range values.
    let mut nan = chad;
    nan[1][2] = f64::NAN;
    assert!(matches!(
        encode_icc_profile_with_chad(&srgb, Some(nan)),
        Err(IccError::MalformedTag(_))
    ));
    let mut inf = chad;
    inf[0][0] = f64::INFINITY;
    assert!(matches!(
        encode_icc_profile_with_chad(&srgb, Some(inf)),
        Err(IccError::MalformedTag(_))
    ));
    let mut oor = chad;
    oor[2][1] = 40_000.0;
    assert!(matches!(
        encode_icc_profile_with_chad(&srgb, Some(oor)),
        Err(IccError::MalformedTag(_))
    ));
    let mut oor_neg = chad;
    oor_neg[0][1] = -32_768.5;
    assert!(matches!(
        encode_icc_profile_with_chad(&srgb, Some(oor_neg)),
        Err(IccError::MalformedTag(_))
    ));

    // Range endpoints are representable and round-trip.
    let mut edge = IDENTITY;
    edge[0][0] = -32_768.0;
    edge[2][2] = 32_767.999_98;
    let edge_bytes = encode_icc_profile_with_chad(&srgb, Some(edge)).expect("edge encode");
    let edge_parsed = parse_icc_chad(&edge_bytes)
        .expect("edge parse")
        .expect("present");
    assert_mat_close(edge_parsed, edge, 2e-5, "edge chad");
}

#[test]
fn bradford_cat_identity_inverse_and_d65_d50() {
    for w in [D50_WHITE, D65_WHITE, D60_WHITE] {
        let m = bradford_cat_matrix(w, w).expect("same white");
        assert_mat_close(m, IDENTITY, 1e-12, "M(w, w)");
    }

    let fwd = bradford_cat_matrix(D65_WHITE, D50_WHITE).expect("d65->d50");
    let back = bradford_cat_matrix(D50_WHITE, D65_WHITE).expect("d50->d65");
    assert_mat_close(mat_mul(fwd, back), IDENTITY, 1e-12, "fwd*back");
    assert_mat_close(mat_mul(back, fwd), IDENTITY, 1e-12, "back*fwd");

    assert_vec_close(mul_vec(fwd, D65_WHITE), D50_WHITE, 1e-10, "M * D65");
    assert_vec_close(mul_vec(back, D50_WHITE), D65_WHITE, 1e-10, "M^-1 * D50");

    // Published ICC v4 / Lindbloom Bradford D65->D50 matrix.
    let reference = [
        [1.047_811_2, 0.022_886_6, -0.050_127_0],
        [0.029_542_4, 0.990_484_4, -0.017_049_1],
        [-0.009_234_5, 0.015_043_6, 0.752_131_6],
    ];
    assert_mat_close(fwd, reference, 5e-4, "published Bradford D65->D50");
    assert_mat_close(
        builtin_d65_to_d50_chad(),
        fwd,
        0.0 + f64::EPSILON,
        "builtin chad",
    );

    let acescg_chad = builtin_acescg_chad();
    assert_vec_close(
        mul_vec(acescg_chad, D60_WHITE),
        D50_WHITE,
        1e-10,
        "ACES white -> D50",
    );

    // Rejections: Y <= 0, non-finite, degenerate cone response.
    assert!(bradford_cat_matrix([0.95, 0.0, 1.08], D50_WHITE).is_err());
    assert!(bradford_cat_matrix([0.95, -1.0, 1.08], D50_WHITE).is_err());
    assert!(bradford_cat_matrix(D65_WHITE, [0.96, 0.0, 0.82]).is_err());
    assert!(bradford_cat_matrix([f64::NAN, 1.0, 1.0], D50_WHITE).is_err());
    assert!(bradford_cat_matrix(D50_WHITE, [1.0, 1.0, f64::INFINITY]).is_err());
    // A source white whose first Bradford cone response is exactly zero.
    let bfd0: [f64; 3] = [0.8951, 0.2664, -0.1614];
    let degenerate = [1.0, 1.0, (bfd0[0] + bfd0[1]) / -bfd0[2]];
    let rho0 = bfd0[0] * degenerate[0] + bfd0[1] * degenerate[1] + bfd0[2] * degenerate[2];
    assert!(rho0.abs() <= 1e-12);
    assert!(bradford_cat_matrix(degenerate, D50_WHITE).is_err());
}

fn samples() -> Vec<[f64; 3]> {
    let mut v = Vec::new();
    for r in [0.0, 0.05, 0.3, 0.5, 0.8, 1.0] {
        for g in [0.0, 0.2, 0.6, 1.0] {
            for b in [0.0, 0.1, 0.45, 0.9, 1.0] {
                v.push([r, g, b]);
            }
        }
    }
    v
}

#[test]
fn compiled_icc_transform_matches_reference_and_preserves_alpha() {
    let srgb = builtin_srgb_icc();
    let p3 = builtin_display_p3_icc();
    let rec2020 = builtin_rec2020_icc();
    let pairs: [(&IccMatrixProfile, &IccMatrixProfile); 4] = [
        (&srgb, &p3),
        (&p3, &srgb),
        (&srgb, &rec2020),
        (&rec2020, &p3),
    ];

    for intent in [
        RenderingIntent::RelativeColorimetric,
        RenderingIntent::Perceptual,
    ] {
        for (src, dst) in pairs {
            let xf = IccTransform::compile(src, dst, intent).expect("compile");
            assert_eq!(xf.intent(), intent);
            let mut slice = samples();
            xf.apply_rgb_slice(&mut slice);
            for (rgb, got) in samples().into_iter().zip(slice) {
                let reference = transform_rgb_icc(rgb, src, dst, intent).expect("reference");
                assert_vec_close(xf.apply_rgb(rgb), reference, 1e-12, "apply_rgb parity");
                assert_vec_close(got, reference, 1e-12, "slice parity");
            }
        }
    }

    // Identity transform has an identity linear matrix.
    let id = IccTransform::compile(&srgb, &srgb, RenderingIntent::RelativeColorimetric)
        .expect("identity");
    assert_mat_close(id.linear_matrix(), IDENTITY, 1e-12, "self transform");

    // AbsoluteColorimetric with chad: forward then backward round-trips.
    let acescg = builtin_acescg_icc();
    let aces_chad = builtin_acescg_chad();
    let d65_chad = builtin_d65_to_d50_chad();
    let fwd = IccTransform::compile_with_chad(
        &acescg,
        Some(aces_chad),
        &rec2020,
        Some(d65_chad),
        RenderingIntent::AbsoluteColorimetric,
    )
    .expect("fwd");
    let back = IccTransform::compile_with_chad(
        &rec2020,
        Some(d65_chad),
        &acescg,
        Some(aces_chad),
        RenderingIntent::AbsoluteColorimetric,
    )
    .expect("back");
    assert_eq!(fwd.intent(), RenderingIntent::AbsoluteColorimetric);
    assert_mat_close(
        mat_mul(back.linear_matrix(), fwd.linear_matrix()),
        IDENTITY,
        1e-10,
        "abs fwd*back",
    );
    // Absolute adaptation actually differs from relative when whites differ.
    let rel = IccTransform::compile(&acescg, &rec2020, RenderingIntent::RelativeColorimetric)
        .expect("rel");
    let diff: f64 = fwd
        .linear_matrix()
        .iter()
        .flatten()
        .zip(rel.linear_matrix().iter().flatten())
        .map(|(a, b)| (a - b).abs())
        .sum();
    assert!(
        diff > 1e-3,
        "absolute adaptation must change the matrix (diff {diff})"
    );
    // ACES white (linear) under absolute intent maps to the BT.2020 image of D60, not D65 white.
    let aces_white = fwd.apply_rgb([0.5, 0.5, 0.5]);
    for c in [0.6, 0.25, 0.9] {
        let rgb = [c, 0.5 * c, 0.3];
        let mid = fwd.apply_rgb(rgb);
        let rt = back.apply_rgb(mid);
        assert_vec_close(rt, rgb, 1e-9, "abs round-trip");
    }
    assert!((aces_white[0] - aces_white[2]).abs() > 1e-3);

    // compile == compile_with_chad(None, None); None falls back to Bradford from wtpt.
    let mut src_d65 = srgb.clone();
    src_d65.wtpt = D65_WHITE;
    let a = IccTransform::compile(&src_d65, &p3, RenderingIntent::AbsoluteColorimetric)
        .expect("compile abs");
    let b = IccTransform::compile_with_chad(
        &src_d65,
        Some(builtin_d65_to_d50_chad()),
        &p3,
        None,
        RenderingIntent::AbsoluteColorimetric,
    )
    .expect("compile abs chad");
    assert_mat_close(a.linear_matrix(), b.linear_matrix(), 1e-12, "wtpt fallback");

    // RGBA f32: alpha bit-identical including -0.0, NaN payload, and odd values.
    let alphas = [
        0.0_f32,
        -0.0,
        1.0,
        0.25,
        f32::from_bits(0x7FC0_1234),
        3.5,
        -1.0e-30,
    ];
    let xf =
        IccTransform::compile(&srgb, &p3, RenderingIntent::RelativeColorimetric).expect("compile");
    let mut rgba: Vec<[f32; 4]> = alphas
        .iter()
        .enumerate()
        .map(|(i, &a)| {
            let t = i as f32 / alphas.len() as f32;
            [t, 1.0 - t, 0.5 * t, a]
        })
        .collect();
    let original = rgba.clone();
    xf.apply_rgba_f32_slice(&mut rgba);
    for (o, n) in original.iter().zip(&rgba) {
        assert_eq!(
            o[3].to_bits(),
            n[3].to_bits(),
            "alpha must be bit-identical"
        );
        let expect = xf.apply_rgb([f64::from(o[0]), f64::from(o[1]), f64::from(o[2])]);
        for c in 0..3 {
            assert_eq!(n[c], expect[c] as f32);
        }
    }
}

#[test]
fn wide_gamut_builtins_roundtrip_and_d50_white_preservation() {
    let srgb = builtin_srgb_icc();
    let builtins = [
        ("rec2020", builtin_rec2020_icc()),
        ("adobe_rgb", builtin_adobe_rgb_icc()),
        ("acescg", builtin_acescg_icc()),
    ];
    for (name, p) in &builtins {
        let sum = [0, 1, 2].map(|i| p.r_xyz[i] + p.g_xyz[i] + p.b_xyz[i]);
        assert_vec_close(sum, D50_WHITE, 1e-6, name);
        assert_eq!(p.wtpt, D50_WHITE, "{name} wtpt");

        let selfx =
            IccTransform::compile(p, p, RenderingIntent::RelativeColorimetric).expect("self");
        assert_vec_close(
            selfx.apply_rgb([1.0, 1.0, 1.0]),
            [1.0, 1.0, 1.0],
            1e-9,
            name,
        );
        let to_srgb = IccTransform::compile(p, &srgb, RenderingIntent::RelativeColorimetric)
            .expect("to srgb");
        assert_vec_close(
            to_srgb.apply_rgb([1.0, 1.0, 1.0]),
            [1.0, 1.0, 1.0],
            1e-4,
            name,
        );
        let from_srgb = IccTransform::compile(&srgb, p, RenderingIntent::RelativeColorimetric)
            .expect("from srgb");
        assert_vec_close(
            from_srgb.apply_rgb([1.0, 1.0, 1.0]),
            [1.0, 1.0, 1.0],
            1e-4,
            name,
        );
        // In-gamut sRGB colours survive srgb -> wide -> srgb.
        for rgb in [[0.2, 0.5, 0.7], [0.9, 0.1, 0.4], [0.5, 0.5, 0.5]] {
            let rt = to_srgb.apply_rgb(from_srgb.apply_rgb(rgb));
            assert_vec_close(rt, rgb, 1e-3, name);
        }

        // Binary encode/parse round-trip.
        let bytes = encode_icc_profile(p);
        let parsed = parse_icc_profile(&bytes).expect("parse builtin");
        for (a, b) in [
            (parsed.r_xyz, p.r_xyz),
            (parsed.g_xyz, p.g_xyz),
            (parsed.b_xyz, p.b_xyz),
        ] {
            assert_vec_close(a, b, 1e-5, name);
        }
        for x in [0.0, 0.01, 0.1, 0.4, 0.75, 1.0] {
            let d = (parsed.r_trc.eval_to_linear(x) - p.r_trc.eval_to_linear(x)).abs();
            assert!(d < 1e-3, "{name} TRC round-trip at {x}: {d}");
        }
        let chad_bytes =
            encode_icc_profile_with_chad(p, Some(builtin_d65_to_d50_chad())).expect("chad enc");
        assert_eq!(parse_icc_profile(&chad_bytes).expect("parse"), parsed);
    }

    // ACEScg stores the ACES->D50 chad and round-trips it.
    let aces = builtin_acescg_icc();
    let bytes = encode_icc_profile_with_chad(&aces, Some(builtin_acescg_chad())).expect("enc");
    let chad = parse_icc_chad(&bytes).expect("parse").expect("present");
    assert_mat_close(chad, builtin_acescg_chad(), 2e-5, "acescg chad");

    // Rec.2020 primaries: un-adapting with the D65 chad recovers the published BT.2020 Y row.
    let rec = builtin_rec2020_icc();
    let inv_chad = bradford_cat_matrix(D50_WHITE, D65_WHITE).expect("inv");
    let y_row = [rec.r_xyz, rec.g_xyz, rec.b_xyz].map(|c| mul_vec(inv_chad, c)[1]);
    assert_vec_close(
        y_row,
        [0.262_700_2, 0.677_998_1, 0.059_301_7],
        1e-6,
        "BT.2020 luma",
    );
}

#[test]
fn compile_with_chad_rejects_singular_chad() {
    let srgb = builtin_srgb_icc();
    let p3 = builtin_display_p3_icc();
    let singular = [[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [0.5, 0.1, 0.2]];
    let zero = [[0.0; 3]; 3];
    for bad in [singular, zero] {
        for intent in [
            RenderingIntent::AbsoluteColorimetric,
            RenderingIntent::RelativeColorimetric,
        ] {
            assert_eq!(
                IccTransform::compile_with_chad(&srgb, Some(bad), &p3, None, intent),
                Err(IccError::SingularMatrix)
            );
            assert_eq!(
                IccTransform::compile_with_chad(&srgb, None, &p3, Some(bad), intent),
                Err(IccError::SingularMatrix)
            );
        }
    }
    // Non-finite chad is malformed, not silently accepted.
    let mut nan = builtin_d65_to_d50_chad();
    nan[1][1] = f64::NAN;
    assert!(matches!(
        IccTransform::compile_with_chad(
            &srgb,
            Some(nan),
            &p3,
            None,
            RenderingIntent::AbsoluteColorimetric
        ),
        Err(IccError::MalformedTag(_))
    ));
    // Singular destination primaries are rejected too.
    let mut flat = p3.clone();
    flat.b_xyz = flat.r_xyz;
    assert_eq!(
        IccTransform::compile(&srgb, &flat, RenderingIntent::RelativeColorimetric),
        Err(IccError::SingularMatrix)
    );
    // A valid chad succeeds.
    assert!(
        IccTransform::compile_with_chad(
            &srgb,
            Some(builtin_d65_to_d50_chad()),
            &p3,
            Some(builtin_d65_to_d50_chad()),
            RenderingIntent::AbsoluteColorimetric,
        )
        .is_ok()
    );
}
