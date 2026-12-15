//! Isolate Vulkan pipeline compilation from scene upload and rendering.
//! Set WGPU_DEBUG=0 or 1 to compare the same shaders without or with debug info.

use gpu::{
    BackendKind, GpuContext, GpuContextOptions,
    compute_rt::{COMPUTE_RT_WGSL, HW_RAY_QUERY_WGSL},
};
use std::{error::Error, time::Instant};

fn vm_rss() -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:").map(|s| s.trim().to_owned()))
        })
        .unwrap_or_else(|| "unavailable".into())
}

fn measure<T>(shader: &str, stage: &str, create: impl FnOnce() -> T) -> T {
    eprintln!("{shader} {stage} start VmRSS={}", vm_rss());
    let start = Instant::now();
    let object = create();
    let ms = start.elapsed().as_secs_f64() * 1e3;
    eprintln!("{shader} {stage} {ms:.3} ms VmRSS={}", vm_rss());
    object
}

fn probe(
    device: &wgpu::Device,
    name: &str,
    source: &str,
) -> Result<wgpu::ComputePipeline, wgpu::Error> {
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = measure(name, "create_shader_module", || {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(name),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        })
    });
    if let Some(error) = pollster::block_on(device.pop_error_scope()) {
        return Err(error);
    }

    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let pipeline = measure(name, "create_compute_pipeline", || {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(name),
            // Let wgpu derive the layout from main so the probe needs no scene resources.
            layout: None,
            module: &module,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        })
    });
    if let Some(error) = pollster::block_on(device.pop_error_scope()) {
        return Err(error);
    }
    Ok(pipeline)
}

fn main() -> Result<(), Box<dyn Error>> {
    let context = GpuContext::new(GpuContextOptions {
        preferred_backend: Some(BackendKind::Vulkan),
        ..Default::default()
    })?;
    let info = context.adapter.get_info();
    eprintln!(
        "adapter={:?} backend={:?} driver={} version={} flags={:?}",
        info.name,
        info.backend,
        info.driver,
        info.driver_info,
        wgpu::InstanceFlags::from_env_or_default()
    );
    let _bvh = probe(&context.device, "compute_rt.wgsl", COMPUTE_RT_WGSL)?;
    let required = wgpu::Features::EXPERIMENTAL_RAY_TRACING_ACCELERATION_STRUCTURE
        | wgpu::Features::EXPERIMENTAL_RAY_QUERY;
    if context.is_software_fallback() || !context.features.contains(required) {
        return Err(format!("no hardware ray query on Vulkan adapter '{}'", info.name).into());
    }
    let _hw = probe(&context.device, "hw_ray_query.wgsl", HW_RAY_QUERY_WGSL)?;
    Ok(())
}
