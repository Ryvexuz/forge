//! Comprehensive tests for `color::hsv_hsl`.

use color::hsv_hsl::{
    Hsl, Hsv, HsvError, Hwb, RANGE_TOLERANCE, Rgb, hex_to_rgb, hsl_to_hsv, hsl_to_rgb, hsv_to_hsl,
    hsv_to_rgb, hwb_to_rgb, rgb_to_hex, rgb_to_hsl, rgb_to_hsv, rgb_to_hwb,
};

const EPS: f64 = 1e-12;

/// Simple deterministic SplitMix64 PRNG (pure `std`, cross-platform).
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1_u64 << 53) as f64)
    }

    fn next_rgb(&mut self) -> Rgb {
        Rgb {
            r: self.next_unit(),
            g: self.next_unit(),
            b: self.next_unit(),
        }
    }
}

fn assert_near(actual: f64, expected: f64, tol: f64, label: &str) {
    let diff = (actual - expected).abs();
    assert!(
        diff <= tol,
        "{label}: expected {expected:.17}, got {actual:.17} (diff {diff:.3e} > tol {tol:.3e})"
    );
}

fn assert_rgb_near(actual: Rgb, expected: Rgb, tol: f64, label: &str) {
    assert_near(actual.r, expected.r, tol, &format!("{label}.r"));
    assert_near(actual.g, expected.g, tol, &format!("{label}.g"));
    assert_near(actual.b, expected.b, tol, &format!("{label}.b"));
}

fn assert_rgb_exact(actual: Rgb, expected: Rgb, label: &str) {
    assert_eq!(actual.r, expected.r, "{label}.r");
    assert_eq!(actual.g, expected.g, "{label}.g");
    assert_eq!(actual.b, expected.b, "{label}.b");
}

const PRIMARIES_AND_SECONDARIES: [(&str, Rgb, f64); 6] = [
    (
        "red",
        Rgb {
            r: 1.0,
            g: 0.0,
            b: 0.0,
        },
        0.0,
    ),
    (
        "yellow",
        Rgb {
            r: 1.0,
            g: 1.0,
            b: 0.0,
        },
        60.0,
    ),
    (
        "green",
        Rgb {
            r: 0.0,
            g: 1.0,
            b: 0.0,
        },
        120.0,
    ),
    (
        "cyan",
        Rgb {
            r: 0.0,
            g: 1.0,
            b: 1.0,
        },
        180.0,
    ),
    (
        "blue",
        Rgb {
            r: 0.0,
            g: 0.0,
            b: 1.0,
        },
        240.0,
    ),
    (
        "magenta",
        Rgb {
            r: 1.0,
            g: 0.0,
            b: 1.0,
        },
        300.0,
    ),
];

#[test]
fn primaries_and_secondaries_to_hsv_exact() {
    for (name, rgb, hue) in PRIMARIES_AND_SECONDARIES {
        let hsv = rgb_to_hsv(rgb).unwrap();
        assert_eq!(
            hsv,
            Hsv {
                h: hue,
                s: 1.0,
                v: 1.0
            },
            "{name}"
        );
    }
}

#[test]
fn primaries_and_secondaries_to_hsl_exact() {
    for (name, rgb, hue) in PRIMARIES_AND_SECONDARIES {
        let hsl = rgb_to_hsl(rgb).unwrap();
        assert_eq!(
            hsl,
            Hsl {
                h: hue,
                s: 1.0,
                l: 0.5
            },
            "{name}"
        );
    }
}

#[test]
fn primaries_and_secondaries_to_hwb_exact() {
    for (name, rgb, hue) in PRIMARIES_AND_SECONDARIES {
        let hwb = rgb_to_hwb(rgb).unwrap();
        assert_eq!(
            hwb,
            Hwb {
                h: hue,
                w: 0.0,
                b: 0.0
            },
            "{name}"
        );
    }
}

#[test]
fn hsv_hsl_hwb_primaries_to_rgb_exact() {
    for (name, expected, hue) in PRIMARIES_AND_SECONDARIES {
        let from_hsv = hsv_to_rgb(Hsv {
            h: hue,
            s: 1.0,
            v: 1.0,
        })
        .unwrap();
        let from_hsl = hsl_to_rgb(Hsl {
            h: hue,
            s: 1.0,
            l: 0.5,
        })
        .unwrap();
        let from_hwb = hwb_to_rgb(Hwb {
            h: hue,
            w: 0.0,
            b: 0.0,
        })
        .unwrap();

        assert_rgb_exact(from_hsv, expected, &format!("{name} hsv"));
        assert_rgb_exact(from_hsl, expected, &format!("{name} hsl"));
        assert_rgb_exact(from_hwb, expected, &format!("{name} hwb"));
    }
}

#[test]
fn achromatic_black_white_mid_grey() {
    let greys = [
        ("black", 0.0),
        ("mid_grey", 0.5),
        ("quarter_grey", 0.25),
        ("white", 1.0),
    ];

    for (name, level) in greys {
        let rgb = Rgb {
            r: level,
            g: level,
            b: level,
        };
        let hsv = rgb_to_hsv(rgb).unwrap();
        assert_eq!(hsv.h, 0.0, "{name} hsv.h");
        assert_eq!(hsv.s, 0.0, "{name} hsv.s");
        assert_eq!(hsv.v, level, "{name} hsv.v");

        let hsl = rgb_to_hsl(rgb).unwrap();
        assert_eq!(hsl.h, 0.0, "{name} hsl.h");
        assert_eq!(hsl.s, 0.0, "{name} hsl.s");
        assert_eq!(hsl.l, level, "{name} hsl.l");

        let hwb = rgb_to_hwb(rgb).unwrap();
        assert_eq!(hwb.h, 0.0, "{name} hwb.h");
        assert_eq!(hwb.w, level, "{name} hwb.w");
        assert_eq!(hwb.b, 1.0 - level, "{name} hwb.b");
    }
}

#[test]
fn hue_360_wraps_to_zero() {
    let hsv_0 = hsv_to_rgb(Hsv {
        h: 0.0,
        s: 0.7,
        v: 0.8,
    })
    .unwrap();
    let hsv_360 = hsv_to_rgb(Hsv {
        h: 360.0,
        s: 0.7,
        v: 0.8,
    })
    .unwrap();
    assert_rgb_exact(hsv_360, hsv_0, "hsv 360");

    let hsl_0 = hsl_to_rgb(Hsl {
        h: 0.0,
        s: 0.6,
        l: 0.4,
    })
    .unwrap();
    let hsl_360 = hsl_to_rgb(Hsl {
        h: 360.0,
        s: 0.6,
        l: 0.4,
    })
    .unwrap();
    assert_rgb_exact(hsl_360, hsl_0, "hsl 360");

    let hwb_0 = hwb_to_rgb(Hwb {
        h: 0.0,
        w: 0.1,
        b: 0.2,
    })
    .unwrap();
    let hwb_360 = hwb_to_rgb(Hwb {
        h: 360.0,
        w: 0.1,
        b: 0.2,
    })
    .unwrap();
    assert_rgb_exact(hwb_360, hwb_0, "hwb 360");

    assert_eq!(
        hsv_to_hsl(Hsv {
            h: 360.0,
            s: 0.5,
            v: 0.5
        })
        .unwrap()
        .h,
        0.0
    );
    assert_eq!(
        hsl_to_hsv(Hsl {
            h: 360.0,
            s: 0.5,
            l: 0.5
        })
        .unwrap()
        .h,
        0.0
    );
}

#[test]
fn negative_hue_wraps_via_rem_euclid() {
    let cases = [
        (-60.0, 300.0),
        (-120.0, 240.0),
        (-180.0, 180.0),
        (-360.0, 0.0),
        (-420.0, 300.0),
    ];

    for (neg, pos) in cases {
        assert_rgb_near(
            hsv_to_rgb(Hsv {
                h: neg,
                s: 0.8,
                v: 0.9,
            })
            .unwrap(),
            hsv_to_rgb(Hsv {
                h: pos,
                s: 0.8,
                v: 0.9,
            })
            .unwrap(),
            EPS,
            &format!("hsv {neg}"),
        );
        assert_rgb_near(
            hsl_to_rgb(Hsl {
                h: neg,
                s: 0.7,
                l: 0.45,
            })
            .unwrap(),
            hsl_to_rgb(Hsl {
                h: pos,
                s: 0.7,
                l: 0.45,
            })
            .unwrap(),
            EPS,
            &format!("hsl {neg}"),
        );
        assert_rgb_near(
            hwb_to_rgb(Hwb {
                h: neg,
                w: 0.15,
                b: 0.25,
            })
            .unwrap(),
            hwb_to_rgb(Hwb {
                h: pos,
                w: 0.15,
                b: 0.25,
            })
            .unwrap(),
            EPS,
            &format!("hwb {neg}"),
        );
    }
}

#[test]
fn large_positive_and_tiny_negative_hue_wrap() {
    let tiny_neg = -1e-16;
    let rgb = hsv_to_rgb(Hsv {
        h: tiny_neg,
        s: 1.0,
        v: 1.0,
    })
    .unwrap();
    assert_rgb_exact(
        rgb,
        Rgb {
            r: 1.0,
            g: 0.0,
            b: 0.0,
        },
        "tiny neg hsv",
    );

    let converted = hsv_to_hsl(Hsv {
        h: tiny_neg,
        s: 1.0,
        v: 1.0,
    })
    .unwrap();
    assert_eq!(converted.h, 0.0);
    assert!(converted.h.is_sign_positive());

    let big_pos = 720.0 + 120.0;
    let hsl = hsl_to_rgb(Hsl {
        h: big_pos,
        s: 1.0,
        l: 0.5,
    })
    .unwrap();
    assert_rgb_exact(
        hsl,
        Rgb {
            r: 0.0,
            g: 1.0,
            b: 0.0,
        },
        "big pos hsl",
    );
}

#[test]
fn hsl_l_half_s_one_equals_pure_hue() {
    for step in 0..36 {
        let hue = f64::from(step) * 10.0;
        let from_hsl = hsl_to_rgb(Hsl {
            h: hue,
            s: 1.0,
            l: 0.5,
        })
        .unwrap();
        let from_hsv = hsv_to_rgb(Hsv {
            h: hue,
            s: 1.0,
            v: 1.0,
        })
        .unwrap();
        let from_hwb = hwb_to_rgb(Hwb {
            h: hue,
            w: 0.0,
            b: 0.0,
        })
        .unwrap();

        assert_rgb_near(from_hsl, from_hsv, EPS, &format!("hue {hue} vs hsv"));
        assert_rgb_near(from_hsl, from_hwb, EPS, &format!("hue {hue} vs hwb"));
    }
}

#[test]
fn hsv_hsl_direct_matches_via_rgb() {
    let mut rng = SplitMix64(0x1234_5678_9abc_def0);
    for i in 0..500 {
        let h = rng.next_unit() * 360.0;
        let s = rng.next_unit();
        let v = rng.next_unit();
        let hsv = Hsv { h, s, v };

        let direct_hsl = hsv_to_hsl(hsv).unwrap();
        let via_rgb_hsl = rgb_to_hsl(hsv_to_rgb(hsv).unwrap()).unwrap();
        assert_near(
            direct_hsl.l,
            via_rgb_hsl.l,
            EPS,
            &format!("sample {i} hsv->hsl l"),
        );
        assert_near(
            direct_hsl.s,
            via_rgb_hsl.s,
            EPS,
            &format!("sample {i} hsv->hsl s"),
        );
        if direct_hsl.s > 1e-9 {
            let dh = (direct_hsl.h - via_rgb_hsl.h).rem_euclid(360.0);
            let dist = dh.min(360.0 - dh);
            assert!(
                dist <= 1e-9,
                "sample {i} hsv->hsl h mismatch: {direct_hsl:?} vs {via_rgb_hsl:?}"
            );
        }

        let hsl = Hsl { h, s, l: v };
        let direct_hsv = hsl_to_hsv(hsl).unwrap();
        let via_rgb_hsv = rgb_to_hsv(hsl_to_rgb(hsl).unwrap()).unwrap();
        assert_near(
            direct_hsv.v,
            via_rgb_hsv.v,
            EPS,
            &format!("sample {i} hsl->hsv v"),
        );
        assert_near(
            direct_hsv.s,
            via_rgb_hsv.s,
            EPS,
            &format!("sample {i} hsl->hsv s"),
        );
        if direct_hsv.s > 1e-9 {
            let dh = (direct_hsv.h - via_rgb_hsv.h).rem_euclid(360.0);
            let dist = dh.min(360.0 - dh);
            assert!(
                dist <= 1e-9,
                "sample {i} hsl->hsv h mismatch: {direct_hsv:?} vs {via_rgb_hsv:?}"
            );
        }
    }
}

#[test]
fn hsv_hsl_direct_achromatic_and_extremes() {
    assert_eq!(
        hsv_to_hsl(Hsv {
            h: 120.0,
            s: 1.0,
            v: 0.0
        })
        .unwrap(),
        Hsl {
            h: 0.0,
            s: 0.0,
            l: 0.0
        }
    );
    assert_eq!(
        hsv_to_hsl(Hsv {
            h: 240.0,
            s: 0.0,
            v: 1.0
        })
        .unwrap(),
        Hsl {
            h: 0.0,
            s: 0.0,
            l: 1.0
        }
    );
    assert_eq!(
        hsl_to_hsv(Hsl {
            h: 90.0,
            s: 0.0,
            l: 0.5
        })
        .unwrap(),
        Hsv {
            h: 0.0,
            s: 0.0,
            v: 0.5
        }
    );
    assert_eq!(
        hsl_to_hsv(Hsl {
            h: 300.0,
            s: 1.0,
            l: 0.0
        })
        .unwrap(),
        Hsv {
            h: 0.0,
            s: 0.0,
            v: 0.0
        }
    );
}

#[test]
fn seeded_roundtrip_rgb_hsv_rgb_1000_samples() {
    let mut rng = SplitMix64(0xA1B2_C3D4_E5F6_0718);
    for i in 0..1000 {
        let rgb = rng.next_rgb();
        let hsv = rgb_to_hsv(rgb).unwrap();
        assert!(
            (0.0..360.0).contains(&hsv.h),
            "sample {i} h out of [0, 360)"
        );
        let back = hsv_to_rgb(hsv).unwrap();
        assert_rgb_near(back, rgb, EPS, &format!("hsv roundtrip {i}"));
    }
}

#[test]
fn seeded_roundtrip_rgb_hsl_rgb_1000_samples() {
    let mut rng = SplitMix64(0xB2C3_D4E5_F607_1829);
    for i in 0..1000 {
        let rgb = rng.next_rgb();
        let hsl = rgb_to_hsl(rgb).unwrap();
        assert!(
            (0.0..360.0).contains(&hsl.h),
            "sample {i} h out of [0, 360)"
        );
        let back = hsl_to_rgb(hsl).unwrap();
        assert_rgb_near(back, rgb, EPS, &format!("hsl roundtrip {i}"));
    }
}

#[test]
fn seeded_roundtrip_rgb_hwb_rgb_1000_samples() {
    let mut rng = SplitMix64(0xC3D4_E5F6_0718_293A);
    for i in 0..1000 {
        let rgb = rng.next_rgb();
        let hwb = rgb_to_hwb(rgb).unwrap();
        assert!(
            (0.0..360.0).contains(&hwb.h),
            "sample {i} h out of [0, 360)"
        );
        let back = hwb_to_rgb(hwb).unwrap();
        assert_rgb_near(back, rgb, EPS, &format!("hwb roundtrip {i}"));
    }
}

#[test]
fn hwb_w_plus_b_gt_one_normalizes_to_grey() {
    let rgb = hwb_to_rgb(Hwb {
        h: 123.0,
        w: 0.6,
        b: 0.6,
    })
    .unwrap();
    assert_rgb_near(
        rgb,
        Rgb {
            r: 0.5,
            g: 0.5,
            b: 0.5,
        },
        EPS,
        "w=0.6 b=0.6",
    );

    let rgb2 = hwb_to_rgb(Hwb {
        h: 310.0,
        w: 0.8,
        b: 0.4,
    })
    .unwrap();
    let expected = 0.8 / 1.2;
    assert_rgb_near(
        rgb2,
        Rgb {
            r: expected,
            g: expected,
            b: expected,
        },
        EPS,
        "w=0.8 b=0.4",
    );

    let rgb3 = hwb_to_rgb(Hwb {
        h: 45.0,
        w: 1.0,
        b: 1.0,
    })
    .unwrap();
    assert_rgb_exact(
        rgb3,
        Rgb {
            r: 0.5,
            g: 0.5,
            b: 0.5,
        },
        "w=1 b=1",
    );
}

#[test]
fn hwb_w_plus_b_eq_one_gives_grey() {
    let rgb = hwb_to_rgb(Hwb {
        h: 215.0,
        w: 0.3,
        b: 0.7,
    })
    .unwrap();
    assert_rgb_near(
        rgb,
        Rgb {
            r: 0.3,
            g: 0.3,
            b: 0.3,
        },
        EPS,
        "w=0.3 b=0.7",
    );
}

#[test]
fn hex_short_and_long_forms() {
    let short_red = hex_to_rgb("#f00").unwrap();
    let long_red = hex_to_rgb("#ff0000").unwrap();
    assert_rgb_exact(
        short_red,
        Rgb {
            r: 1.0,
            g: 0.0,
            b: 0.0,
        },
        "#f00",
    );
    assert_rgb_exact(long_red, short_red, "#ff0000");

    let short_teal = hex_to_rgb("#08a").unwrap();
    let long_teal = hex_to_rgb("#0088aa").unwrap();
    assert_rgb_exact(short_teal, long_teal, "#08a vs #0088aa");

    assert_eq!(
        rgb_to_hex(Rgb {
            r: 1.0,
            g: 0.0,
            b: 0.5
        }),
        "#ff0080"
    );
    assert_eq!(rgb_to_hex(hex_to_rgb("#1a2b3c").unwrap()), "#1a2b3c");
}

#[test]
fn hex_case_insensitivity() {
    assert_rgb_exact(
        hex_to_rgb("#AbCdEf").unwrap(),
        hex_to_rgb("#abcdef").unwrap(),
        "mixed vs lower",
    );
    assert_rgb_exact(
        hex_to_rgb("#ABCDEF").unwrap(),
        hex_to_rgb("#abcdef").unwrap(),
        "upper vs lower",
    );
    assert_rgb_exact(
        hex_to_rgb("#Fa9").unwrap(),
        hex_to_rgb("#fa9").unwrap(),
        "short mixed vs lower",
    );
    assert_eq!(rgb_to_hex(hex_to_rgb("#ABCDEF").unwrap()), "#abcdef");
}

#[test]
fn hex_rounding_half_up_boundary() {
    assert_eq!(
        rgb_to_hex(Rgb {
            r: 0.5 / 255.0,
            g: 1.5 / 255.0,
            b: 127.5 / 255.0,
        }),
        "#010280"
    );
    assert_eq!(
        rgb_to_hex(Rgb {
            r: 0.4999 / 255.0,
            g: 2.5 / 255.0,
            b: 254.5 / 255.0,
        }),
        "#0003ff"
    );
}

#[test]
fn hex_invalid_inputs_return_hex_channel_error() {
    let invalids = [
        "",
        "#",
        "#1",
        "#12",
        "#1234",
        "#12345",
        "#1234567",
        "#12345678",
        "ff0000",
        "f00",
        "##ff00",
        "#ggg",
        "#zzzzzz",
        "#ff000g",
        "#héllo",
        "#00 000",
    ];
    for input in invalids {
        assert_eq!(
            hex_to_rgb(input),
            Err(HsvError::OutOfRange { channel: "hex" }),
            "expected hex error for {input:?}"
        );
    }
}

#[test]
fn non_finite_inputs_return_non_finite() {
    let bad = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    for v in bad {
        assert_eq!(
            rgb_to_hsv(Rgb {
                r: v,
                g: 0.5,
                b: 0.5
            }),
            Err(HsvError::NonFinite)
        );
        assert_eq!(
            rgb_to_hsl(Rgb {
                r: 0.5,
                g: v,
                b: 0.5
            }),
            Err(HsvError::NonFinite)
        );
        assert_eq!(
            rgb_to_hwb(Rgb {
                r: 0.5,
                g: 0.5,
                b: v
            }),
            Err(HsvError::NonFinite)
        );
        assert_eq!(
            hsv_to_rgb(Hsv {
                h: v,
                s: 0.5,
                v: 0.5
            }),
            Err(HsvError::NonFinite)
        );
        assert_eq!(
            hsl_to_rgb(Hsl {
                h: 0.0,
                s: v,
                l: 0.5
            }),
            Err(HsvError::NonFinite)
        );
        assert_eq!(
            hwb_to_rgb(Hwb {
                h: 0.0,
                w: 0.5,
                b: v
            }),
            Err(HsvError::NonFinite)
        );
        assert_eq!(
            hsv_to_hsl(Hsv { h: 0.0, s: 0.5, v }),
            Err(HsvError::NonFinite)
        );
        assert_eq!(
            hsl_to_hsv(Hsl {
                h: v,
                s: 0.5,
                l: 0.5
            }),
            Err(HsvError::NonFinite)
        );
    }
}

#[test]
fn out_of_range_names_each_channel() {
    let over = 1.0 + 1e-9;
    let under = -1e-9;

    assert_eq!(
        rgb_to_hsv(Rgb {
            r: over,
            g: 0.5,
            b: 0.5
        }),
        Err(HsvError::OutOfRange { channel: "r" })
    );
    assert_eq!(
        rgb_to_hsl(Rgb {
            r: 0.5,
            g: under,
            b: 0.5
        }),
        Err(HsvError::OutOfRange { channel: "g" })
    );
    assert_eq!(
        rgb_to_hwb(Rgb {
            r: 0.5,
            g: 0.5,
            b: over
        }),
        Err(HsvError::OutOfRange { channel: "b" })
    );
    assert_eq!(
        hsv_to_rgb(Hsv {
            h: 120.0,
            s: over,
            v: 0.5
        }),
        Err(HsvError::OutOfRange { channel: "s" })
    );
    assert_eq!(
        hsv_to_rgb(Hsv {
            h: 120.0,
            s: 0.5,
            v: under
        }),
        Err(HsvError::OutOfRange { channel: "v" })
    );
    assert_eq!(
        hsl_to_rgb(Hsl {
            h: 120.0,
            s: under,
            l: 0.5
        }),
        Err(HsvError::OutOfRange { channel: "s" })
    );
    assert_eq!(
        hsl_to_rgb(Hsl {
            h: 120.0,
            s: 0.5,
            l: over
        }),
        Err(HsvError::OutOfRange { channel: "l" })
    );
    assert_eq!(
        hwb_to_rgb(Hwb {
            h: 120.0,
            w: over,
            b: 0.0
        }),
        Err(HsvError::OutOfRange { channel: "w" })
    );
    assert_eq!(
        hwb_to_rgb(Hwb {
            h: 120.0,
            w: 0.0,
            b: under
        }),
        Err(HsvError::OutOfRange { channel: "b" })
    );
    assert_eq!(
        hsv_to_hsl(Hsv {
            h: 10.0,
            s: over,
            v: 0.5
        }),
        Err(HsvError::OutOfRange { channel: "s" })
    );
    assert_eq!(
        hsl_to_hsv(Hsl {
            h: 10.0,
            s: 0.5,
            l: over
        }),
        Err(HsvError::OutOfRange { channel: "l" })
    );
}

#[test]
fn boundary_values_zero_one_and_tolerance_band() {
    assert!(
        rgb_to_hsv(Rgb {
            r: 0.0,
            g: 0.0,
            b: 0.0
        })
        .is_ok()
    );
    assert!(
        rgb_to_hsv(Rgb {
            r: 1.0,
            g: 1.0,
            b: 1.0
        })
        .is_ok()
    );
    assert!(
        hsv_to_rgb(Hsv {
            h: 0.0,
            s: 0.0,
            v: 0.0
        })
        .is_ok()
    );
    assert!(
        hsv_to_rgb(Hsv {
            h: 0.0,
            s: 1.0,
            v: 1.0
        })
        .is_ok()
    );
    assert!(
        hsl_to_rgb(Hsl {
            h: 0.0,
            s: 0.0,
            l: 0.0
        })
        .is_ok()
    );
    assert!(
        hsl_to_rgb(Hsl {
            h: 0.0,
            s: 1.0,
            l: 1.0
        })
        .is_ok()
    );
    assert!(
        hwb_to_rgb(Hwb {
            h: 0.0,
            w: 0.0,
            b: 0.0
        })
        .is_ok()
    );
    assert!(
        hwb_to_rgb(Hwb {
            h: 0.0,
            w: 1.0,
            b: 0.0
        })
        .is_ok()
    );

    // Within 1e-12 tolerance: accepted and clamped.
    let tiny = RANGE_TOLERANCE * 0.5;
    let hsv = rgb_to_hsv(Rgb {
        r: -tiny,
        g: 1.0 + tiny,
        b: 0.0,
    })
    .unwrap();
    assert_eq!(
        hsv,
        Hsv {
            h: 120.0,
            s: 1.0,
            v: 1.0
        }
    );

    // Strictly beyond 1e-12 tolerance: rejected.
    assert_eq!(
        rgb_to_hsv(Rgb {
            r: -RANGE_TOLERANCE * 2.0,
            g: 0.5,
            b: 0.5
        }),
        Err(HsvError::OutOfRange { channel: "r" })
    );
}

#[test]
fn rgb_to_hex_never_panics_on_non_finite_or_out_of_range() {
    assert_eq!(
        rgb_to_hex(Rgb {
            r: f64::NAN,
            g: f64::NEG_INFINITY,
            b: f64::INFINITY,
        }),
        "#0000ff"
    );
    assert_eq!(
        rgb_to_hex(Rgb {
            r: -10.0,
            g: 0.5,
            b: 42.0,
        }),
        "#0080ff"
    );
}

#[test]
fn error_display_and_source() {
    let nf = HsvError::NonFinite;
    assert!(!nf.to_string().is_empty());
    let oor = HsvError::OutOfRange { channel: "s" };
    assert!(oor.to_string().contains('s'));
    let err: &dyn std::error::Error = &oor;
    assert!(err.source().is_none());
}
