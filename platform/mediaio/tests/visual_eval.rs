use mediaio::visual_eval::{
    CropRegion, EvalImage, EvalOptions, SilhouetteMode, ciede2000, encode_eval_png, evaluate,
    evaluate_with_options, extract_crop, generate_comparison_sheet_png, generate_crop_png,
};

#[test]
fn visual_eval_ciede2000_sharma_reference_pairs() {
    // Verified reference pairs from Sharma, Wu, Dalal (2005) "The CIEDE2000 Color-Difference Formula".
    let pairs = [
        ([50.0, 2.6772, -79.7751], [50.0, 0.0, -82.7485], 2.0425),
        ([50.0, 3.1571, -77.2803], [50.0, 0.0, -82.7485], 2.8615),
        ([50.0, 2.8361, -74.0200], [50.0, 0.0, -82.7485], 3.4412),
        ([50.0, -1.3802, -84.2814], [50.0, 0.0, -82.7485], 1.0000),
        ([50.0, 2.5, 0.0], [50.0, 0.0, -2.5], 4.3065),
        ([60.2574, -34.0099, 36.2677], [60.4626, -34.1751, 39.4387], 1.2644),
        ([50.0, 0.0, 0.0], [50.0, 0.0, 0.0], 0.0),
    ];
    for (a, b, expected) in pairs {
        let actual = ciede2000(a, b);
        assert!(
            (actual - expected).abs() < 5e-4,
            "CIEDE2000({a:?}, {b:?}) = {actual:.6}, expected {expected:.4}"
        );
    }
}

#[test]
fn visual_eval_identical_and_perturbed_ordering() {
    let w = 64_u32;
    let h = 64_u32;
    let mut ref_data = vec![0.0_f32; (w as usize) * (h as usize) * 4];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) as usize) * 4;
            let dx = x as f32 - 32.0;
            let dy = y as f32 - 32.0;
            let in_circle = dx * dx + dy * dy <= 20.0 * 20.0;
            if in_circle {
                ref_data[idx] = (x as f32) / 64.0;
                ref_data[idx + 1] = (y as f32) / 64.0;
                ref_data[idx + 2] = if (x + y) % 8 < 4 { 0.8 } else { 0.2 };
                ref_data[idx + 3] = 1.0;
            } else {
                ref_data[idx + 3] = 0.0;
            }
        }
    }
    let ref_img = EvalImage::from_linear_rgba32f(w, h, &ref_data).unwrap();

    let same = evaluate(&ref_img, &ref_img).unwrap();
    assert_eq!(same.rmse, 0.0);
    assert!(same.psnr_db.is_infinite());
    assert!((same.ssim - 1.0).abs() < 1e-6);
    assert!((same.ms_ssim - 1.0).abs() < 1e-6);
    assert!((same.gradient_similarity - 1.0).abs() < 1e-6);
    assert!(same.ciede2000_mean < 1e-9);
    assert!((same.silhouette_iou - 1.0).abs() < 1e-9);
    assert!((same.silhouette_dice - 1.0).abs() < 1e-9);
    assert!(same.luminance_delta.abs() < 1e-9);
    assert!(same.white_balance_delta < 1e-9);

    // Mildly shifted white balance + shifted silhouette
    let mut mild_data = ref_data.clone();
    for px in mild_data.as_chunks_mut::<4>().0 {
        if px[3] > 0.5 {
            px[0] = (px[0] + 0.04).min(1.0);
            px[2] = (px[2] - 0.03).max(0.0);
        }
    }
    let mild_img = EvalImage::from_linear_rgba32f(w, h, &mild_data).unwrap();
    let mild_m = evaluate(&ref_img, &mild_img).unwrap();
    assert!(mild_m.psnr_db > 25.0 && mild_m.psnr_db < 45.0);
    assert!(mild_m.white_balance_delta > 0.5);
    assert!((mild_m.silhouette_iou - 1.0).abs() < 1e-9);

    // Shifted silhouette -> lower IoU/Dice
    let mut shifted_data = vec![0.0_f32; ref_data.len()];
    for y in 0..h {
        for x in 4..w {
            let src = ((y * w + (x - 4)) as usize) * 4;
            let dst = ((y * w + x) as usize) * 4;
            shifted_data[dst..dst + 4].copy_from_slice(&ref_data[src..src + 4]);
        }
    }
    let shifted_img = EvalImage::from_linear_rgba32f(w, h, &shifted_data).unwrap();
    let shifted_m = evaluate_with_options(
        &ref_img,
        &shifted_img,
        EvalOptions {
            silhouette: SilhouetteMode::AlphaThreshold(0.5),
            ms_ssim_scales: 4,
        },
    )
    .unwrap();
    assert!(shifted_m.silhouette_iou < 0.85 && shifted_m.silhouette_iou > 0.5);
    assert!(shifted_m.silhouette_dice > shifted_m.silhouette_iou);
    assert!(shifted_m.psnr_db < mild_m.psnr_db);
}

#[test]
fn visual_eval_comparison_sheet_and_crop_png() {
    let w = 48_u32;
    let h = 32_u32;
    let mut a = vec![0_u8; (w * h * 3) as usize];
    let mut b = vec![0_u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) as usize) * 3;
            a[idx] = ((x * 5) & 255) as u8;
            a[idx + 1] = ((y * 7) & 255) as u8;
            a[idx + 2] = 128;
            b[idx] = a[idx].saturating_add(15);
            b[idx + 1] = a[idx + 1];
            b[idx + 2] = a[idx + 2].saturating_sub(15);
        }
    }
    let img_a = EvalImage::from_srgb_u8(w, h, 3, &a).unwrap();
    let img_b = EvalImage::from_srgb_u8(w, h, 3, &b).unwrap();

    let crop = CropRegion {
        x: 8,
        y: 4,
        width: 16,
        height: 12,
    };
    let sub = extract_crop(&img_a, crop).unwrap();
    assert_eq!((sub.width, sub.height), (16, 12));

    let crop_png = generate_crop_png(&img_a, crop).unwrap();
    let full_png = encode_eval_png(&img_a).unwrap();
    assert!(crop_png.starts_with(b"\x89PNG"));
    assert!(full_png.starts_with(b"\x89PNG"));

    let sheet_png = generate_comparison_sheet_png(&img_a, &img_b, &[crop], 8.0).unwrap();
    let dec = mediaio::png::decode_png_raw(&sheet_png, &mediaio::limits::DecodeLimits::standard_4k())
        .unwrap();
    // Width = max(48*3 + 8, 16*3 + 8) = 152, Height = 32 + 4 + 12 = 48
    assert_eq!((dec.width, dec.height), (152, 48));
}
