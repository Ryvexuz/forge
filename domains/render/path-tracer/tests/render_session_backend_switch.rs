//! Exercise the same GPU session across backend changes whenever ray queries are available.
use gpu::compute_rt::RayTracingBackend::{ComputeBvh, HardwareRayQuery};
use path_tracer::color_pipeline::ColorPipeline;
use path_tracer::usd_rt::{PreparedRtScene, RenderSession, RtJobParams};
use scene::openusd_bridge::UsdLoadOptions;
use scene::usd_backend::UsdBackendKind;
use std::path::Path;

fn main() {
    let (mut scene, _) = PreparedRtScene::load_usd_with_backend(
        Path::new("../../../core/scene/tests/fixtures/usd/transforms.usda"),
        &UsdLoadOptions::default(),
        Some(UsdBackendKind::PureRust),
    )
    .expect("prepare quad");
    let mut session = RenderSession::new();
    let mut job = RtJobParams {
        width: 32,
        height: 32,
        spp: 1,
        max_bounces: 2,
        color_pipeline: ColorPipeline::Khronos,
        ..Default::default()
    };
    // Auto enables both pipelines on capable adapters. Starting with ComputeBvh
    // would force a new tracer on the hardware request and clear the cache.
    let initial = session
        .render(&mut scene, &job)
        .expect("initial Auto render");
    if initial.active_rt_backend == ComputeBvh {
        eprintln!(
            "SKIP render_session_backend_switch: {} has no hardware ray query",
            initial.adapter_name
        );
        return;
    }
    assert_eq!(initial.active_rt_backend, HardwareRayQuery);
    job.rt_backend = ComputeBvh;
    let compute = session.render(&mut scene, &job).expect("switch to compute");
    assert_eq!(compute.active_rt_backend, ComputeBvh);
    assert_eq!(compute.accel_stats.backend, ComputeBvh);
    assert_eq!(compute.accel_stats.blas_count, 0);

    job.rt_backend = HardwareRayQuery;
    let hardware = session
        .render(&mut scene, &job)
        .expect("switch back to hardware");
    assert_eq!(hardware.active_rt_backend, HardwareRayQuery);
    assert_eq!(hardware.accel_stats.backend, HardwareRayQuery);
    assert!(hardware.accel_stats.blas_count > 0);
    assert_eq!(hardware.output_sha256, initial.output_sha256);
    println!(
        "PASS render_session_backend_switch on {}",
        hardware.adapter_name
    );
}
