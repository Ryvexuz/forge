//! Exercise the actual display shader with the same linear inputs as the native OCIO fixture.
use color::reference::{GPU_CODE_TOLERANCE, LUT_SIZE, PATCHES};
use gpu::compute_rt::{
    GpuPathTracer, RayTracingBackend, RtCamera, RtEnvironment, RtRenderParams, RtToneMapMode,
    cornell_pbr_test_scene,
};
use path_tracer::color_pipeline::Aces2ColorContext;

#[test]
fn aces_display_matches_reference_on_each_available_backend() {
    let context = Aces2ColorContext::new(LUT_SIZE).expect("OCIO display LUT");
    // Look straight up from above the geometry into a constant sky. Every ray
    // must see the patch, independently of subpixel sampling and backend.
    let camera = RtCamera::look_at([0., 100., 0.], [0., 101., 0.], [0., 0., 1.], 0.25, 0., 1.);
    let params = RtRenderParams {
        width: 8,
        height: 8,
        samples_per_dispatch: 1,
        sample_offset: 0,
        max_bounces: 2,
        base_seed: 35,
        reset_accum: true,
        exposure_scale: 1.,
        tone_map: RtToneMapMode::Lut3D,
        readback_hdr: true,
    };
    let mut checked = std::collections::HashSet::new();
    for adapter in gpu::list_backends() {
        let backend = adapter.backend;
        if !checked.insert(backend) {
            continue;
        }
        let mut tracer = GpuPathTracer::with_backend_and_rt(backend, RayTracingBackend::ComputeBvh)
            .expect("initialize compute renderer");
        assert_eq!(tracer.backend(), backend);
        println!(
            "ADAPTER {backend:?} {} software={}",
            tracer.adapter_name(),
            tracer.is_software_fallback()
        );
        let (mut scene, _, _) = cornell_pbr_test_scene();
        tracer.upload_scene(&mut scene).unwrap();
        tracer.set_lut3d(Some(&context.gpu_lut)).unwrap();
        let mut peak = 0;
        let mut wrong_view = 0;
        for patch in PATCHES {
            let sky = RtEnvironment {
                enabled: true,
                zenith: patch.linear_rgb,
                horizon: patch.linear_rgb,
                ..RtEnvironment::default()
            };
            let frame = tracer.render(&camera, &sky, &params).unwrap();
            let hdr = frame.hdr_rgba32f.unwrap();
            assert_eq!(hdr.len(), 64);
            assert_eq!(frame.display_rgba8.len(), 64 * 4);
            let expected = patch.display_codes();
            for (input, pixel) in hdr.iter().zip(frame.display_rgba8.as_chunks::<4>().0) {
                for c in 0..3 {
                    assert!(
                        (input[c] - patch.linear_rgb[c]).abs() < 1e-5,
                        "{patch:?} {input:?}"
                    );
                    let error = pixel[c].abs_diff(expected[c]);
                    assert!(
                        error <= GPU_CODE_TOLERANCE,
                        "{backend:?} {patch:?} {pixel:?}"
                    );
                    peak = peak.max(error);
                }
                // The sky is opaque. Straight alpha is checked at the color boundary.
                assert_eq!(pixel[3], 255);
            }
            let raw = tracer
                .render(
                    &camera,
                    &sky,
                    &RtRenderParams {
                        tone_map: RtToneMapMode::RawSrgb,
                        ..params
                    },
                )
                .unwrap();
            assert_eq!(raw.display_rgba8.len(), 64 * 4);
            if raw
                .display_rgba8
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| (0..3).any(|c| pixel[c].abs_diff(expected[c]) > GPU_CODE_TOLERANCE))
            {
                wrong_view += 1;
            }
        }
        println!(
            "reference patches={} peak_codes={peak} raw_mismatches={wrong_view}",
            PATCHES.len()
        );
        assert!(wrong_view > 0, "raw sRGB passed as the ACES view");
    }
    assert!(!checked.is_empty(), "no render backend available");
}
