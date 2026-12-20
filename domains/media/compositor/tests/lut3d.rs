use compositor::lut3d::{Interp, Lut3d, LutError, MAX_LUT_SIZE, MIN_LUT_SIZE, NanPolicy};

fn assert_rgb_close(actual: [f32; 3], expected: [f32; 3], tol: f32, context: &str) {
    for c in 0..3 {
        let diff = (actual[c] - expected[c]).abs();
        assert!(
            diff <= tol,
            "{context}: channel {c} mismatch: actual={actual:?}, expected={expected:?}, diff={diff} > {tol}"
        );
    }
}

fn affine_lut(size: usize, matrix: [[f32; 3]; 3], offset: [f32; 3]) -> Lut3d {
    let denom = (size - 1) as f32;
    let mut table = Vec::with_capacity(size * size * size);
    for b in 0..size {
        let bf = b as f32 / denom;
        for g in 0..size {
            let gf = g as f32 / denom;
            for r in 0..size {
                let rf = r as f32 / denom;
                let x = [rf, gf, bf];
                table.push(eval_affine(x, matrix, offset));
            }
        }
    }
    Lut3d {
        size,
        domain_min: [0.0, 0.0, 0.0],
        domain_max: [1.0, 1.0, 1.0],
        table,
        title: Some("Affine Test".to_owned()),
    }
}

fn eval_affine(rgb: [f32; 3], m: [[f32; 3]; 3], o: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * rgb[0] + m[0][1] * rgb[1] + m[0][2] * rgb[2] + o[0],
        m[1][0] * rgb[0] + m[1][1] * rgb[1] + m[1][2] * rgb[2] + o[1],
        m[2][0] * rgb[0] + m[2][1] * rgb[1] + m[2][2] * rgb[2] + o[2],
    ]
}

fn sample_grid(n: usize) -> Vec<[f32; 3]> {
    let mut out = Vec::with_capacity(n * n * n);
    let denom = (n - 1) as f32;
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                out.push([r as f32 / denom, g as f32 / denom, b as f32 / denom]);
            }
        }
    }
    out
}

#[test]
fn identity_luts_sizes_2_17_33_exact() {
    for size in [2_usize, 17, 33] {
        let lut = Lut3d::identity(size).expect("valid identity LUT");
        assert_eq!(lut.size, size);
        assert_eq!(lut.table.len(), size * size * size);
        assert_eq!(lut.domain_min, [0.0, 0.0, 0.0]);
        assert_eq!(lut.domain_max, [1.0, 1.0, 1.0]);

        // Continuous interior and boundary samples for Trilinear and Tetrahedral.
        let samples = sample_grid(7);
        for rgb in samples {
            for interp in [Interp::Trilinear, Interp::Tetrahedral] {
                let got = lut.apply(rgb, interp).expect("apply identity");
                assert_rgb_close(got, rgb, 1e-6, &format!("size={size} {interp:?}"));
            }
        }

        // Exact lattice points for every mode, including Nearest.
        let denom = (size - 1) as f32;
        for b in [0, size / 2, size - 1] {
            for g in [0, size / 2, size - 1] {
                for r in [0, size / 2, size - 1] {
                    let pt = [r as f32 / denom, g as f32 / denom, b as f32 / denom];
                    for interp in [Interp::Nearest, Interp::Trilinear, Interp::Tetrahedral] {
                        let got = lut.apply(pt, interp).expect("apply lattice");
                        assert_rgb_close(got, pt, 1e-6, &format!("lattice size={size} {interp:?}"));
                    }
                }
            }
        }
    }
}

#[test]
fn lattice_points_reproduced_exactly_for_arbitrary_data() {
    let size = 3_usize;
    let mut table = Vec::with_capacity(size * size * size);
    for idx in 0..(size * size * size) {
        let f = idx as f32;
        table.push([f * 0.13 - 0.5, (f * f) * 0.01 + 0.2, 3.0 - f * 0.07]);
    }
    let lut = Lut3d {
        size,
        domain_min: [0.0, 0.0, 0.0],
        domain_max: [1.0, 1.0, 1.0],
        table: table.clone(),
        title: None,
    };

    let denom = (size - 1) as f32;
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                let pt = [r as f32 / denom, g as f32 / denom, b as f32 / denom];
                let expected = table[(b * size + g) * size + r];
                for interp in [Interp::Nearest, Interp::Trilinear, Interp::Tetrahedral] {
                    let got = lut.apply(pt, interp).expect("apply lattice");
                    assert_eq!(
                        got, expected,
                        "expected exact lattice value at ({r},{g},{b}) for {interp:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn red_fastest_ordering_matches_cube_spec() {
    let cube = "\
LUT_3D_SIZE 2
0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
";
    let lut = Lut3d::parse_cube(cube).expect("parse size 2 cube");
    let cases = [
        ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
        ([1.0, 0.0, 0.0], [1.0, 0.0, 0.0]),
        ([0.0, 1.0, 0.0], [0.0, 1.0, 0.0]),
        ([1.0, 1.0, 0.0], [1.0, 1.0, 0.0]),
        ([0.0, 0.0, 1.0], [0.0, 0.0, 1.0]),
        ([1.0, 0.0, 1.0], [1.0, 0.0, 1.0]),
        ([0.0, 1.0, 1.0], [0.0, 1.0, 1.0]),
        ([1.0, 1.0, 1.0], [1.0, 1.0, 1.0]),
    ];
    for (input, expected) in cases {
        for interp in [Interp::Nearest, Interp::Trilinear, Interp::Tetrahedral] {
            assert_eq!(lut.apply(input, interp).unwrap(), expected);
        }
    }
}

#[test]
fn trilinear_and_tetrahedral_exact_on_linear_lut() {
    let matrix = [
        [0.85, 0.12, -0.05],
        [-0.08, 1.15, 0.04],
        [0.06, -0.10, 0.92],
    ];
    let offset = [0.03, -0.02, 0.05];
    let lut = affine_lut(5, matrix, offset);

    for rgb in sample_grid(11) {
        let expected = eval_affine(rgb, matrix, offset);
        let tri = lut.apply(rgb, Interp::Trilinear).expect("trilinear");
        let tet = lut.apply(rgb, Interp::Tetrahedral).expect("tetrahedral");
        assert_rgb_close(tri, expected, 1e-6, "trilinear affine");
        assert_rgb_close(tet, expected, 1e-6, "tetrahedral affine");
        assert_rgb_close(tri, tet, 1e-6, "tri vs tet");
    }
}

#[test]
fn tetrahedral_all_six_orderings_match_affine() {
    let matrix = [
        [1.20, -0.35, 0.15],
        [0.25, 0.80, -0.10],
        [-0.15, 0.40, 0.95],
    ];
    let offset = [-0.1, 0.2, 0.05];
    let lut = affine_lut(2, matrix, offset);

    // Explicitly hit all 6 tetrahedra inside [0, 1]^3.
    let samples = [
        [0.8, 0.5, 0.2], // r >= g >= b
        [0.8, 0.2, 0.5], // r >= b > g
        [0.5, 0.2, 0.8], // b > r >= g
        [0.5, 0.8, 0.2], // g > r >= b
        [0.2, 0.8, 0.5], // g >= b > r
        [0.2, 0.5, 0.8], // b > g > r
    ];
    for rgb in samples {
        let expected = eval_affine(rgb, matrix, offset);
        let got = lut.apply(rgb, Interp::Tetrahedral).expect("tet");
        assert_rgb_close(got, expected, 1e-6, &format!("sample={rgb:?}"));
    }
}

#[test]
fn tetrahedral_preserves_neutral_grays_on_gray_preserving_lut() {
    // Only the gray diagonal corners (0,0,0) and (1,1,1) are neutral gray;
    // the 6 off-diagonal corners have strong asymmetric color casts.
    let mut table = vec![[0.0, 0.0, 0.0]; 8];
    table[0] = [0.10, 0.10, 0.10]; // (0,0,0) neutral
    table[1] = [0.95, 0.05, 0.00]; // (1,0,0) strongly red
    table[2] = [0.00, 0.90, 0.10]; // (0,1,0) strongly green
    table[3] = [0.90, 0.85, 0.00]; // (1,1,0) yellow
    table[4] = [0.00, 0.10, 0.99]; // (0,0,1) strongly blue
    table[5] = [0.99, 0.00, 0.80]; // (1,0,1) magenta
    table[6] = [0.00, 0.85, 0.95]; // (0,1,1) cyan
    table[7] = [0.88, 0.88, 0.88]; // (1,1,1) neutral

    let lut = Lut3d {
        size: 2,
        domain_min: [0.0, 0.0, 0.0],
        domain_max: [1.0, 1.0, 1.0],
        table,
        title: None,
    };

    for i in 0..=20 {
        let g = i as f32 / 20.0;
        let out = lut
            .apply([g, g, g], Interp::Tetrahedral)
            .expect("tetrahedral gray");
        assert_eq!(out[0], out[1], "gray mismatch r vs g at {g}");
        assert_eq!(out[1], out[2], "gray mismatch g vs b at {g}");
        let expected = (1.0 - g) * 0.10 + g * 0.88;
        assert_rgb_close(out, [expected, expected, expected], 1e-6, "gray value");
    }

    // Sanity check: trilinear DOES drift off neutral at midpoint due to asymmetric corners.
    let tri_mid = lut.apply([0.5, 0.5, 0.5], Interp::Trilinear).unwrap();
    assert!((tri_mid[0] - tri_mid[1]).abs() > 1e-3 || (tri_mid[1] - tri_mid[2]).abs() > 1e-3);
}

#[test]
fn out_of_domain_clamping_and_infinities() {
    let lut = Lut3d::identity(5).unwrap();
    let cases = [
        ([-0.5, -10.0, -0.001], [0.0, 0.0, 0.0]),
        ([1.5, 100.0, 1.001], [1.0, 1.0, 1.0]),
        ([-2.0, 0.5, 2.0], [0.0, 0.5, 1.0]),
        ([f32::NEG_INFINITY, 0.25, f32::INFINITY], [0.0, 0.25, 1.0]),
    ];
    for (input, expected) in cases {
        for interp in [Interp::Nearest, Interp::Trilinear, Interp::Tetrahedral] {
            let got = lut.apply(input, interp).expect("clamped apply");
            assert_rgb_close(got, expected, 1e-6, &format!("{input:?} {interp:?}"));
        }
    }
}

#[test]
fn custom_domain_normalization_and_mapping() {
    let cube = "\
TITLE \"Custom Domain\"
DOMAIN_MIN -1.0 0.0 10.0
DOMAIN_MAX  3.0 2.0 20.0
LUT_3D_SIZE 2
0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
";
    let lut = Lut3d::parse_cube(cube).expect("parse custom domain");
    assert_eq!(lut.domain_min, [-1.0, 0.0, 10.0]);
    assert_eq!(lut.domain_max, [3.0, 2.0, 20.0]);

    for interp in [Interp::Trilinear, Interp::Tetrahedral] {
        assert_rgb_close(
            lut.apply([-1.0, 0.0, 10.0], interp).unwrap(),
            [0.0, 0.0, 0.0],
            1e-6,
            "domain min",
        );
        assert_rgb_close(
            lut.apply([3.0, 2.0, 20.0], interp).unwrap(),
            [1.0, 1.0, 1.0],
            1e-6,
            "domain max",
        );
        assert_rgb_close(
            lut.apply([1.0, 1.0, 15.0], interp).unwrap(),
            [0.5, 0.5, 0.5],
            1e-6,
            "domain mid",
        );
        assert_rgb_close(
            lut.apply([0.0, 0.5, 17.5], interp).unwrap(),
            [0.25, 0.25, 0.75],
            1e-6,
            "domain quarter",
        );
        // Outside custom domain clamps to [0, 1].
        assert_rgb_close(
            lut.apply([-5.0, 9.0, 12.5], interp).unwrap(),
            [0.0, 1.0, 0.25],
            1e-6,
            "domain clamp",
        );
    }
}

#[test]
fn crlf_and_lf_parse_identically() {
    let lf = "\
# Header comment
TITLE \"Line Ending Check\"

DOMAIN_MIN 0.0 0.0 0.0
DOMAIN_MAX 1.0 1.0 1.0
LUT_3D_SIZE 2

0.0 0.0 0.0
1.0 0.0 0.0
0.0 1.0 0.0
1.0 1.0 0.0
0.0 0.0 1.0
1.0 0.0 1.0
0.0 1.0 1.0
1.0 1.0 1.0
";
    let crlf = lf.replace('\n', "\r\n");
    let lut_lf = Lut3d::parse_cube(lf).expect("parse LF");
    let lut_crlf = Lut3d::parse_cube(&crlf).expect("parse CRLF");
    assert_eq!(lut_lf, lut_crlf);
}

#[test]
fn comments_blank_lines_and_title_with_hash_and_escapes() {
    let cube = "\
   # leading whitespace comment

TITLE \"Grade #1 \\\"Warm\\\" \\\\ Test\"
# comment between keywords
LUT_3D_SIZE 2
# comment before data
0 0 0
  # comment inside data

1 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
# trailing comment
";
    let lut = Lut3d::parse_cube(cube).expect("parse with comments and escapes");
    assert_eq!(lut.title.as_deref(), Some("Grade #1 \"Warm\" \\ Test"));

    let serialized = lut.to_cube_string().expect("serialize");
    let reparsed = Lut3d::parse_cube(&serialized).expect("reparse");
    assert_eq!(reparsed.title, lut.title);
}

#[test]
fn unsupported_1d_and_input_range_keywords_rejected() {
    for (key, body) in [
        ("LUT_1D_SIZE", "LUT_1D_SIZE 1024\n"),
        (
            "LUT_1D_INPUT_RANGE",
            "# comment\nLUT_1D_INPUT_RANGE 0.0 1.0\n",
        ),
        (
            "LUT_3D_INPUT_RANGE",
            "\n\nLUT_3D_INPUT_RANGE 0.0 1.0\nLUT_3D_SIZE 2\n",
        ),
    ] {
        let err = Lut3d::parse_cube(body).expect_err("must reject unsupported keyword");
        match err {
            LutError::Unsupported { key: got, line } => {
                assert_eq!(got, key);
                assert!(line >= 1);
            }
            other => panic!("expected Unsupported({key}), got {other:?}"),
        }
    }
}

#[test]
fn size_validation_and_duplicate_size_rejected() {
    assert_eq!(Lut3d::identity(0), Err(LutError::InvalidSize(0)));
    assert_eq!(Lut3d::identity(1), Err(LutError::InvalidSize(1)));
    assert_eq!(
        Lut3d::identity(MAX_LUT_SIZE + 1),
        Err(LutError::InvalidSize(MAX_LUT_SIZE + 1))
    );
    assert!(Lut3d::identity(MIN_LUT_SIZE).is_ok());

    assert_eq!(
        Lut3d::parse_cube("LUT_3D_SIZE 1\n0 0 0\n"),
        Err(LutError::InvalidSize(1))
    );
    assert_eq!(
        Lut3d::parse_cube("LUT_3D_SIZE 257\n"),
        Err(LutError::InvalidSize(257))
    );
    assert_eq!(
        Lut3d::parse_cube("LUT_3D_SIZE 2\nLUT_3D_SIZE 2\n"),
        Err(LutError::DuplicateSize { line: 2 })
    );
}

#[test]
fn duplicate_headers_and_missing_size_rejected() {
    assert_eq!(
        Lut3d::parse_cube("# only comments\n\n"),
        Err(LutError::MissingSize)
    );
    assert_eq!(
        Lut3d::parse_cube("TITLE \"A\"\nTITLE \"B\"\nLUT_3D_SIZE 2\n"),
        Err(LutError::DuplicateTitle { line: 2 })
    );
    assert_eq!(
        Lut3d::parse_cube("DOMAIN_MIN 0 0 0\nDOMAIN_MIN 0 0 0\nLUT_3D_SIZE 2\n"),
        Err(LutError::DuplicateDomain {
            line: 2,
            key: "DOMAIN_MIN",
        })
    );
    assert_eq!(
        Lut3d::parse_cube("DOMAIN_MAX 1 1 1\nDOMAIN_MAX 1 1 1\nLUT_3D_SIZE 2\n"),
        Err(LutError::DuplicateDomain {
            line: 2,
            key: "DOMAIN_MAX",
        })
    );
}

#[test]
fn malformed_lines_report_accurate_line_numbers() {
    let cases = [
        ("LUT_3D_SIZE 2\n0.0 0.0\n", 2),
        ("LUT_3D_SIZE 2\n# ok\n0.0 0.0 0.0 0.0\n", 3),
        ("LUT_3D_SIZE 2\n0.0 nope 0.0\n", 2),
        ("TITLE unquoted\nLUT_3D_SIZE 2\n", 1),
        ("LUT_3D_SIZE -2\n", 1),
        ("LUT_3D_SIZE +2\n", 1),
        ("UNKNOWN_KEY 1 2 3\nLUT_3D_SIZE 2\n", 1),
        ("LUT_3D_SIZE 2\n0 0 0\nTITLE \"Late\"\n", 3),
    ];
    for (input, expected_line) in cases {
        let err = Lut3d::parse_cube(input).expect_err("expected parse error");
        match err {
            LutError::Parse { line, msg } => {
                assert_eq!(line, expected_line, "input={input:?}, msg={msg}");
                assert!(!msg.is_empty());
            }
            other => panic!("expected Parse error for {input:?}, got {other:?}"),
        }
    }
}

#[test]
fn non_finite_values_rejected_in_parse_domain_and_table() {
    for bad in ["NaN", "inf", "-inf", "1e40"] {
        let cube = format!("LUT_3D_SIZE 2\n0 0 {bad}\n");
        let err = Lut3d::parse_cube(&cube).expect_err("must reject non-finite entry");
        match err {
            LutError::NonFinite { line: Some(2), .. } => {}
            other => panic!("expected NonFinite line 2 for {bad}, got {other:?}"),
        }
    }

    let bad_dom = "DOMAIN_MIN 0.0 nan 0.0\nLUT_3D_SIZE 2\n";
    assert!(matches!(
        Lut3d::parse_cube(bad_dom),
        Err(LutError::NonFinite { line: Some(1), .. })
    ));

    let mut lut = Lut3d::identity(2).unwrap();
    lut.table[3] = [0.0, f32::NAN, 0.0];
    assert!(matches!(lut.validate(), Err(LutError::NonFinite { .. })));
    assert!(matches!(
        lut.to_cube_string(),
        Err(LutError::NonFinite { .. })
    ));
    assert!(matches!(
        lut.apply([1.0, 1.0, 0.0], Interp::Nearest),
        Err(LutError::NonFinite { .. })
    ));
}

#[test]
fn domain_min_ge_domain_max_rejected() {
    let cases = [
        "DOMAIN_MIN 1.0 0.0 0.0\nDOMAIN_MAX 1.0 1.0 1.0\n",
        "DOMAIN_MIN 0.0 2.0 0.0\nDOMAIN_MAX 1.0 1.0 1.0\n",
        "DOMAIN_MIN 0.0 0.0 -0.0\nDOMAIN_MAX 1.0 1.0 0.0\n",
    ];
    let body = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
    for header in cases {
        let text = format!("{header}{body}");
        assert!(
            matches!(
                Lut3d::parse_cube(&text),
                Err(LutError::InvalidDomain { .. })
            ),
            "expected InvalidDomain for {header:?}"
        );
    }
}

#[test]
fn entry_count_mismatch_and_bounded_prealloc() {
    let too_few = "LUT_3D_SIZE 2\n0 0 0\n1 0 0\n";
    assert_eq!(
        Lut3d::parse_cube(too_few),
        Err(LutError::EntryCountMismatch {
            expected: 8,
            actual: 2,
        })
    );

    let too_many = "\
LUT_3D_SIZE 2
0 0 0
1 0 0
0 1 0
1 1 0
0 0 1
1 0 1
0 1 1
1 1 1
0.5 0.5 0.5
";
    assert_eq!(
        Lut3d::parse_cube(too_many),
        Err(LutError::EntryCountMismatch {
            expected: 8,
            actual: 9,
        })
    );

    // Valid size 256 header with only 1 entry must fail fast without allocating 256^3 entries.
    let huge_header = "LUT_3D_SIZE 256\n0.0 0.0 0.0\n";
    assert_eq!(
        Lut3d::parse_cube(huge_header),
        Err(LutError::EntryCountMismatch {
            expected: 256 * 256 * 256,
            actual: 1,
        })
    );
}

#[test]
fn serialize_parse_round_trip_and_fixed_6_decimals() {
    let mut lut = Lut3d::identity(5).unwrap();
    lut.title = Some("Studio Show LUT".to_owned());
    lut.domain_min = [-0.25, -0.0, 0.1];
    lut.domain_max = [1.5, 1.0, 2.0];
    // Inject -0.0 to ensure serializer canonicalizes to 0.000000.
    lut.table[0] = [-0.0, 0.0, 0.123456];

    let text = lut.to_cube_string().expect("serialize");
    assert!(
        !text.contains("\r\n"),
        "serializer must emit LF line endings"
    );
    assert!(!text.contains("-0.000000"), "must not emit negative zero");
    assert!(text.contains("TITLE \"Studio Show LUT\"\n"));
    assert!(text.contains("LUT_3D_SIZE 5\n"));
    assert!(text.contains("DOMAIN_MIN -0.250000 0.000000 0.100000\n"));
    assert!(text.contains("DOMAIN_MAX 1.500000 1.000000 2.000000\n"));
    assert!(text.contains("0.000000 0.000000 0.123456\n"));

    let reparsed = Lut3d::parse_cube(&text).expect("reparse");
    assert_eq!(reparsed.size, lut.size);
    assert_eq!(reparsed.title, lut.title);
    assert_rgb_close(reparsed.domain_min, lut.domain_min, 1e-6, "domain_min");
    assert_rgb_close(reparsed.domain_max, lut.domain_max, 1e-6, "domain_max");
    assert_eq!(reparsed.table.len(), lut.table.len());
    for (i, (a, b)) in reparsed.table.iter().zip(lut.table.iter()).enumerate() {
        assert_rgb_close(*a, *b, 1e-6, &format!("entry {i}"));
    }

    // Second serialization is byte-for-byte identical.
    assert_eq!(reparsed.to_cube_string().unwrap(), text);
}

#[test]
fn nan_policy_error_and_passthrough() {
    let lut = Lut3d::identity(2).unwrap();
    let nan_px = [0.25, f32::NAN, 0.75];

    let err = lut
        .apply(nan_px, Interp::Trilinear)
        .expect_err("default apply rejects NaN");
    assert!(matches!(err, LutError::NanInput { .. }));

    assert!(matches!(
        lut.apply_with_policy(nan_px, Interp::Tetrahedral, NanPolicy::Error),
        Err(LutError::NanInput { .. })
    ));

    let passed = lut
        .apply_with_policy(nan_px, Interp::Trilinear, NanPolicy::PassThrough)
        .expect("PassThrough returns input unchanged");
    assert_eq!(passed[0], 0.25);
    assert!(passed[1].is_nan());
    assert_eq!(passed[2], 0.75);
}

#[test]
fn apply_image_rgb_and_rgba_preserve_alpha_and_atomic_on_nan_error() {
    let lut = affine_lut(
        2,
        [[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5]],
        [0.1, 0.2, 0.3],
    );

    // Stride 3 (RGB)
    let mut rgb_buf = [0.0, 0.0, 0.0, 1.0, 0.5, 0.2];
    lut.apply_image(&mut rgb_buf, 3, Interp::Trilinear, NanPolicy::Error)
        .expect("apply rgb image");
    assert_rgb_close(
        [rgb_buf[0], rgb_buf[1], rgb_buf[2]],
        [0.1, 0.2, 0.3],
        1e-6,
        "px0",
    );
    assert_rgb_close(
        [rgb_buf[3], rgb_buf[4], rgb_buf[5]],
        [0.6, 0.45, 0.4],
        1e-6,
        "px1",
    );

    // Stride 4 (RGBA) preserves alpha channel unchanged.
    let mut rgba_buf = [0.2, 0.4, 0.6, 0.77, 1.0, 1.0, 1.0, 0.12];
    lut.apply_image(&mut rgba_buf, 4, Interp::Tetrahedral, NanPolicy::Error)
        .expect("apply rgba image");
    assert_rgb_close(
        [rgba_buf[0], rgba_buf[1], rgba_buf[2]],
        [0.2, 0.4, 0.6],
        1e-6,
        "rgba px0",
    );
    assert_eq!(rgba_buf[3], 0.77);
    assert_rgb_close(
        [rgba_buf[4], rgba_buf[5], rgba_buf[6]],
        [0.6, 0.7, 0.8],
        1e-6,
        "rgba px1",
    );
    assert_eq!(rgba_buf[7], 0.12);

    // NaN in second pixel under NanPolicy::Error leaves buffer untouched.
    let mut nan_buf = [0.2, 0.4, 0.6, 1.0, f32::NAN, 0.0, 0.0, 0.5];
    let original = nan_buf;
    assert!(matches!(
        lut.apply_image(&mut nan_buf, 4, Interp::Trilinear, NanPolicy::Error),
        Err(LutError::NanInput { .. })
    ));
    assert_eq!(nan_buf[0..4], original[0..4]);
    assert!(nan_buf[4].is_nan());
    assert_eq!(nan_buf[5..8], original[5..8]);

    // NaN under PassThrough leaves NaN pixel untouched while grading valid pixels.
    lut.apply_image(&mut nan_buf, 4, Interp::Trilinear, NanPolicy::PassThrough)
        .expect("passthrough image");
    assert_rgb_close(
        [nan_buf[0], nan_buf[1], nan_buf[2]],
        [0.2, 0.4, 0.6],
        1e-6,
        "valid px",
    );
    assert!(nan_buf[4].is_nan());
    assert_eq!(nan_buf[7], 0.5);
}

#[test]
fn apply_image_rejects_bad_stride_and_length_and_accepts_empty() {
    let lut = Lut3d::identity(2).unwrap();
    let mut buf = [0.1, 0.2, 0.3, 0.4];

    assert_eq!(
        lut.apply_image(&mut buf, 0, Interp::Trilinear, NanPolicy::Error),
        Err(LutError::InvalidStride(0))
    );
    assert_eq!(
        lut.apply_image(&mut buf, 2, Interp::Trilinear, NanPolicy::Error),
        Err(LutError::InvalidStride(2))
    );
    assert_eq!(
        lut.apply_image(&mut buf, 3, Interp::Trilinear, NanPolicy::Error),
        Err(LutError::InvalidBufferLength { len: 4, stride: 3 })
    );

    let mut empty: [f32; 0] = [];
    assert!(
        lut.apply_image(&mut empty, 4, Interp::Tetrahedral, NanPolicy::Error)
            .is_ok()
    );
}

#[test]
fn invalid_manual_lut_and_title_newline_rejected() {
    let mut bad_table = Lut3d::identity(2).unwrap();
    bad_table.table.pop();
    assert_eq!(
        bad_table.apply([0.5, 0.5, 0.5], Interp::Trilinear),
        Err(LutError::EntryCountMismatch {
            expected: 8,
            actual: 7,
        })
    );

    let mut bad_title = Lut3d::identity(2).unwrap();
    bad_title.title = Some("line1\nline2".to_owned());
    assert!(matches!(
        bad_title.to_cube_string(),
        Err(LutError::InvalidTitle(_))
    ));
}

#[test]
fn determinism_and_error_display() {
    let lut = affine_lut(
        5,
        [[0.9, 0.05, 0.02], [-0.03, 1.05, 0.01], [0.01, -0.04, 0.98]],
        [0.01, 0.0, -0.02],
    );
    let s1 = lut.to_cube_string().unwrap();
    let s2 = lut.to_cube_string().unwrap();
    assert_eq!(s1, s2);

    let p1 = Lut3d::parse_cube(&s1).unwrap();
    let p2 = Lut3d::parse_cube(&s2).unwrap();
    assert_eq!(p1, p2);

    for rgb in sample_grid(6) {
        for interp in [Interp::Nearest, Interp::Trilinear, Interp::Tetrahedral] {
            let a = p1.apply(rgb, interp).unwrap();
            let b = p2.apply(rgb, interp).unwrap();
            for c in 0..3 {
                assert_eq!(a[c].to_bits(), b[c].to_bits());
            }
        }
    }

    let msg = LutError::Parse {
        line: 42,
        msg: "boom".to_owned(),
    }
    .to_string();
    assert!(msg.contains("42") && msg.contains("boom"));
}
