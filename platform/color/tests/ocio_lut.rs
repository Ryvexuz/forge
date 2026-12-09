use std::time::Instant;

use color::ocio::{Lut3D, WorkingSpace};
use color::ocio_lut::{
    BakedLut3D, LutDomain, SharedAcesDisplayContext, bake_aces_srgb_lut3d, bake_lut3d,
    create_aces_srgb_display_processor, create_colorspace_processor, rgba32f_to_rgba8_bytes,
    rgba32f_to_rgba8_clamped, srgb_rgba8_to_linear_rgba32f,
};
use color::ocio_native::OcioNativeError;

fn eval_lut_accuracy(
    lut: &BakedLut3D,
    reference_proc: &color::ocio_native::OcioStaticCpuProcessor,
    probes: &[[f32; 4]],
    tetrahedral: bool,
) -> (f64, f64) {
    let mut ref_out = probes.to_vec();
    reference_proc
        .apply_rgba_f32_slice(&mut ref_out)
        .expect("OCIO CPU reference transform");

    let mut lut_out = probes.to_vec();
    if tetrahedral {
        for px in &mut lut_out {
            let rgb = lut.sample_tetrahedral([px[0], px[1], px[2]]);
            px[0] = rgb[0];
            px[1] = rgb[1];
            px[2] = rgb[2];
        }
    } else {
        lut.apply_rgba_f32(&mut lut_out);
    }

    let mut max_abs_err = 0.0_f64;
    let mut sq_sum = 0.0_f64;
    let mut count = 0_usize;

    for (got, expected) in lut_out.iter().zip(ref_out.iter()) {
        assert!(
            (got[3] - expected[3]).abs() < 1e-6,
            "alpha channel changed: got={} expected={}",
            got[3],
            expected[3]
        );
        for ch in 0..3 {
            let err = (f64::from(got[ch]) - f64::from(expected[ch])).abs();
            if err > max_abs_err {
                max_abs_err = err;
            }
            sq_sum += err * err;
            count += 1;
        }
    }
    let rms_err = (sq_sum / count as f64).sqrt();
    (max_abs_err, rms_err)
}

#[test]
fn ocio_lut3d_baking_determinism_and_aces2_accuracy() {
    let proc_acescg = create_aces_srgb_display_processor(WorkingSpace::AcesCg)
        .expect("ACEScg -> ACES 2.0 SDR Rec.709 processor");
    let proc_lin_srgb = create_aces_srgb_display_processor(WorkingSpace::LinearSrgb)
        .expect("Linear Rec.709 -> ACES 2.0 SDR Rec.709 processor");

    // 1. Determinism: baking twice with identical inputs must match bit-for-bit.
    let lut33_a = bake_lut3d(33, LutDomain::aces_hdr_default(), &proc_acescg).unwrap();
    let lut33_b =
        bake_aces_srgb_lut3d(33, WorkingSpace::AcesCg, LutDomain::aces_hdr_default()).unwrap();
    assert_eq!(lut33_a, lut33_b, "3D LUT baking must be strictly deterministic");
    assert_eq!(lut33_a.entries_rgba_f32().len(), 33 * 33 * 33);

    let lut65_hdr = bake_lut3d(65, LutDomain::aces_hdr_default(), &proc_acescg).unwrap();
    assert_eq!(lut65_hdr.entries_rgba_f32().len(), 65 * 65 * 65);

    let lut33_lin = bake_lut3d(33, LutDomain::unit_linear(), &proc_lin_srgb).unwrap();
    let lut65_lin = bake_lut3d(65, LutDomain::unit_linear(), &proc_lin_srgb).unwrap();

    // 2. Scene-referred HDR probes across [0.02, 8.0] (physically plausible positive albedo/lighting).
    let mut hdr_probes = Vec::with_capacity(13 * 13 * 13);
    for r in 0..13 {
        for g in 0..13 {
            for b in 0..13 {
                let map = |i: usize| -> f32 {
                    let t = (i as f32 + 0.35) / 13.0;
                    0.02 + t.powf(2.2) * 7.98
                };
                hdr_probes.push([map(r), map(g), map(b), 0.75]);
            }
        }
    }

    let (max33_tri, rms33_tri) = eval_lut_accuracy(&lut33_a, &proc_acescg, &hdr_probes, false);
    let (max65_tri, rms65_tri) = eval_lut_accuracy(&lut65_hdr, &proc_acescg, &hdr_probes, false);
    let (max33_tet, rms33_tet) = eval_lut_accuracy(&lut33_a, &proc_acescg, &hdr_probes, true);
    let (max65_tet, rms65_tet) = eval_lut_accuracy(&lut65_hdr, &proc_acescg, &hdr_probes, true);
    println!(
        "LUT3D HDR [0.02, 8.0]^3 (ACEScg -> ACES 2.0 SDR Rec.709):\n  \
         33^3 trilinear:   max_abs_err={max33_tri:.5e} rms_err={rms33_tri:.5e}\n  \
         65^3 trilinear:   max_abs_err={max65_tri:.5e} rms_err={rms65_tri:.5e}\n  \
         33^3 tetrahedral: max_abs_err={max33_tet:.5e} rms_err={rms33_tet:.5e}\n  \
         65^3 tetrahedral: max_abs_err={max65_tet:.5e} rms_err={rms65_tet:.5e}"
    );

    assert!(
        rms65_tri < rms33_tri && rms65_tet < rms33_tet,
        "65^3 LUT must refine 33^3 accuracy"
    );
    assert!(
        rms33_tri < 2.0e-2 && rms65_tri < 6.0e-3,
        "HDR trilinear RMS error exceeded threshold: 33={rms33_tri}, 65={rms65_tri}"
    );
    assert!(
        rms33_tet < 1.5e-2 && rms65_tet < 4.0e-3,
        "HDR tetrahedral RMS error exceeded threshold: 33={rms33_tet}, 65={rms65_tet}"
    );

    // 2b. In-gamut Rec.709-chromaticity HDR probes converted to ACEScg (no extreme AP1 gamut-cusp outliers).
    let mut rec709_hdr_in_acescg = Vec::with_capacity(11 * 11 * 11);
    for r in 0..11 {
        for g in 0..11 {
            for b in 0..11 {
                let lr = 0.02 + ((r as f32 + 0.35) / 11.0).powi(2) * 5.0;
                let lg = 0.02 + ((g as f32 + 0.35) / 11.0).powi(2) * 5.0;
                let lb = 0.02 + ((b as f32 + 0.35) / 11.0).powi(2) * 5.0;
                // Linear Rec.709 -> ACEScg AP1 matrix
                let ar = 0.6131324 * lr + 0.339_538 * lg + 0.0474167 * lb;
                let ag = 0.0701244 * lr + 0.916_394 * lg + 0.0134515 * lb;
                let ab = 0.0205877 * lr + 0.1095745 * lg + 0.8697854 * lb;
                rec709_hdr_in_acescg.push([ar, ag, ab, 1.0]);
            }
        }
    }
    let (max33_ig, rms33_ig) =
        eval_lut_accuracy(&lut33_a, &proc_acescg, &rec709_hdr_in_acescg, false);
    let (max65_ig, rms65_ig) =
        eval_lut_accuracy(&lut65_hdr, &proc_acescg, &rec709_hdr_in_acescg, false);
    println!(
        "LUT3D HDR In-Gamut Rec.709->ACEScg [0.02, 5.0]: \
         33^3 max_abs_err={max33_ig:.5e} rms_err={rms33_ig:.5e} | \
         65^3 max_abs_err={max65_ig:.5e} rms_err={rms65_ig:.5e}"
    );
    assert!(
        rms65_ig < rms33_ig && rms33_ig < 4.0e-3 && rms65_ig < 1.5e-3,
        "In-gamut HDR LUT RMS error exceeded threshold: 33={rms33_ig}, 65={rms65_ig}"
    );

    // 3. Linear [0, 1]^3 probe grid for LinearSrgb -> ACES 2.0 SDR Rec.709 + .cube round-trip.
    let mut sdr_probes = Vec::with_capacity(13 * 13 * 13);
    for r in 0..13 {
        for g in 0..13 {
            for b in 0..13 {
                sdr_probes.push([
                    (r as f32 + 0.31) / 13.0,
                    (g as f32 + 0.47) / 13.0,
                    (b as f32 + 0.19) / 13.0,
                    0.5,
                ]);
            }
        }
    }
    let (max_lin33, rms_lin33) = eval_lut_accuracy(&lut33_lin, &proc_lin_srgb, &sdr_probes, false);
    let (max_lin65, rms_lin65) = eval_lut_accuracy(&lut65_lin, &proc_lin_srgb, &sdr_probes, false);
    println!(
        "LUT3D Linear [0,1]^3 (LinRec709 -> ACES 2.0 SDR Rec.709): \
         33^3 max_abs_err={max_lin33:.5e} rms_err={rms_lin33:.5e} | \
         65^3 max_abs_err={max_lin65:.5e} rms_err={rms_lin65:.5e}"
    );
    assert!(
        rms_lin65 < rms_lin33 && rms_lin33 < 3.0e-3 && rms_lin65 < 1.0e-3,
        "Linear LUT error exceeded threshold: 33=({max_lin33}, {rms_lin33}), 65=({max_lin65}, {rms_lin65})"
    );

    // .cube round-trip parity
    let cube_txt = lut33_lin.to_cube_string("ACES2_LinRec709_33").unwrap();
    let parsed_cube = Lut3D::parse_cube(&cube_txt).unwrap();
    for px in &sdr_probes[..64] {
        let a = lut33_lin.sample_trilinear([px[0], px[1], px[2]]);
        let b = parsed_cube.sample_trilinear([f64::from(px[0]), f64::from(px[1]), f64::from(px[2])]);
        for ch in 0..3 {
            assert!((f64::from(a[ch]) - b[ch]).abs() < 1e-5);
        }
    }
}

#[test]
fn ocio_hdr_rgba32f_helpers_and_throughput() {
    let ctx = SharedAcesDisplayContext::new_srgb(
        WorkingSpace::AcesCg,
        33,
        LutDomain::aces_hdr_default(),
    )
    .expect("SharedAcesDisplayContext init");

    const W: u32 = 512;
    const H: u32 = 512;
    let n = (W as usize) * (H as usize);
    let mut img_ref = Vec::with_capacity(n);
    for y in 0..H {
        for x in 0..W {
            let u = (x as f32) / ((W - 1) as f32);
            let v = (y as f32) / ((H - 1) as f32);
            img_ref.push([0.01 + u * 4.0, 0.02 + v * 2.5, 0.01 + (1.0 - u) * 1.5, 0.85]);
        }
    }

    let t_cpu0 = Instant::now();
    let cpu_par = ctx
        .cpu_processor
        .transform_rgba_f32(W, H, &img_ref)
        .expect("parallel OCIO CPU transform");
    let cpu_secs = t_cpu0.elapsed().as_secs_f64();

    let mut cpu_seq = img_ref.clone();
    ctx.cpu_processor
        .apply_rgba_f32(W, H, &mut cpu_seq)
        .expect("single-threaded OCIO CPU transform");
    assert_eq!(cpu_par, cpu_seq, "parallel OCIO must match single-threaded bit-for-bit");

    let mut lut_img = img_ref.clone();
    let t_lut0 = Instant::now();
    ctx.baked_lut.apply_rgba_f32(&mut lut_img);
    let lut_secs = t_lut0.elapsed().as_secs_f64();

    let cpu_mpix_s = (n as f64 / 1e6) / cpu_secs.max(1e-9);
    let lut_mpix_s = (n as f64 / 1e6) / lut_secs.max(1e-9);

    let mut sq = 0.0_f64;
    let mut max_err = 0.0_f64;
    for (a, b) in lut_img.iter().zip(cpu_par.iter()) {
        for ch in 0..3 {
            let e = (f64::from(a[ch]) - f64::from(b[ch])).abs();
            max_err = max_err.max(e);
            sq += e * e;
        }
    }
    let rms_err = (sq / ((n * 3) as f64)).sqrt();
    println!(
        "OCIO HDR 512x512 throughput: OCIO_CPU_parallel={cpu_mpix_s:.2} MPix/s ({:.2} ms), \
         LUT33_CPU={lut_mpix_s:.2} MPix/s ({:.2} ms), max_abs_err={max_err:.5e}, rms_err={rms_err:.5e}",
        cpu_secs * 1e3,
        lut_secs * 1e3
    );
    assert!(rms_err < 6.0e-3, "512x512 LUT vs OCIO rms_err={rms_err}");

    // Display quantization & sRGB8->linear roundtrip helpers.
    let rgba8_arr = rgba32f_to_rgba8_clamped(&cpu_par);
    let rgba8_bytes = rgba32f_to_rgba8_bytes(&cpu_par);
    assert_eq!(rgba8_arr.len(), n);
    assert_eq!(rgba8_bytes.len(), n * 4);
    assert_eq!(rgba8_bytes[0..4], rgba8_arr[0]);

    let decoded_lin = srgb_rgba8_to_linear_rgba32f(&rgba8_bytes[..64]).unwrap();
    assert_eq!(decoded_lin.len(), 16);
    for px in &decoded_lin {
        assert!((px[3] - 0.85).abs() < 0.005);
    }

    // Colorspace processor helper sanity (ACEScg -> Linear Rec.709).
    let cs_proc = create_colorspace_processor("ACEScg", "Linear Rec.709 (sRGB)").unwrap();
    let mut grey = [[0.18_f32, 0.18, 0.18, 1.0]];
    cs_proc.apply_rgba_f32_slice(&mut grey).unwrap();
    assert!((grey[0][0] - 0.18).abs() < 5e-4);
}

#[test]
fn ocio_lut3d_rejects_invalid_size_and_domain() {
    let proc = create_aces_srgb_display_processor(WorkingSpace::AcesCg).unwrap();
    assert!(matches!(
        bake_lut3d(1, LutDomain::unit_linear(), &proc),
        Err(OcioNativeError::InvalidArgument(_))
    ));
    assert!(matches!(
        bake_lut3d(130, LutDomain::unit_linear(), &proc),
        Err(OcioNativeError::InvalidArgument(_))
    ));
    assert!(matches!(
        bake_lut3d(
            17,
            LutDomain::Linear {
                min: [1.0, 0.0, 0.0],
                max: [1.0, 1.0, 1.0],
            },
            &proc
        ),
        Err(OcioNativeError::InvalidArgument(_))
    ));
    assert!(matches!(
        bake_lut3d(
            17,
            LutDomain::Log2Shaper {
                epsilon: 0.0,
                max_linear: 16.0,
            },
            &proc
        ),
        Err(OcioNativeError::InvalidArgument(_))
    ));
    assert!(matches!(
        srgb_rgba8_to_linear_rgba32f(&[0, 1, 2]),
        Err(OcioNativeError::InvalidArgument(_))
    ));
}
