//! Exercise the hardware shader even when the only adapter is software Vulkan.

use gpu::compute_rt::HW_RAY_QUERY_WGSL;
use wgpu::naga::{
    Module, RayQueryFunction, ShaderStage, Statement,
    back::spv,
    front::wgsl,
    proc::{BoundsCheckPolicies, BoundsCheckPolicy},
    valid::{Capabilities, ValidationFlags, Validator},
};

// Inlining used to multiply seven material call sites by three light-specific
// shadow loops. Check the sites before inlining, including their callers.
fn check_ray_query_sites(module: &Module) {
    let mut initializers = Vec::new();
    let mut light_callers = Vec::new();
    let mut shadow_callers = Vec::new();
    let functions = module.functions.iter().map(|(_, function)| function);
    let entries = module.entry_points.iter().map(|entry| &entry.function);
    for function in functions.chain(entries) {
        let caller = function.name.as_deref().unwrap_or("<unnamed>");
        let mut blocks = vec![&function.body];
        while let Some(block) = blocks.pop() {
            for statement in block {
                match statement {
                    Statement::Block(inner) => blocks.push(inner),
                    Statement::If { accept, reject, .. } => blocks.extend([accept, reject]),
                    Statement::Switch { cases, .. } => {
                        blocks.extend(cases.iter().map(|case| &case.body));
                    }
                    Statement::Loop {
                        body, continuing, ..
                    } => blocks.extend([body, continuing]),
                    Statement::RayQuery {
                        fun: RayQueryFunction::Initialize { .. },
                        ..
                    } => initializers.push(caller),
                    Statement::Call { function, .. } => {
                        match module.functions[*function].name.as_deref() {
                            Some("sample_direct_lights") => light_callers.push(caller),
                            Some("trace_shadow_transmittance") => shadow_callers.push(caller),
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    initializers.sort_unstable();
    assert_eq!(
        initializers,
        ["trace_path", "trace_shadow_transmittance"],
        "rayQueryInitialize sites"
    );
    assert_eq!(light_callers, ["trace_path"], "sample_direct_lights calls");
    assert_eq!(
        shadow_callers,
        ["sample_direct_lights"],
        "trace_shadow_transmittance calls"
    );
}

#[test]
fn hardware_ray_query_emits_spirv() {
    let module = wgsl::parse_str(HW_RAY_QUERY_WGSL)
        .unwrap_or_else(|error| panic!("{}", error.emit_to_string(HW_RAY_QUERY_WGSL)));
    let info = Validator::new(
        ValidationFlags::all(),
        Capabilities::default() | Capabilities::RAY_QUERY,
    )
    .validate(&module)
    .unwrap_or_else(|error| panic!("{}", error.emit_to_string(HW_RAY_QUERY_WGSL)));
    check_ray_query_sites(&module);
    let pipeline = spv::PipelineOptions {
        shader_stage: ShaderStage::Compute,
        entry_point: "main".into(),
    };
    // Fix the writer settings across Rust profiles. Model Vulkan with robust buffer access 2.
    let mut options = spv::Options {
        lang_version: (1, 3),
        flags: spv::WriterFlags::LABEL_VARYINGS | spv::WriterFlags::FORCE_POINT_SIZE,
        bounds_check_policies: BoundsCheckPolicies {
            index: BoundsCheckPolicy::Restrict,
            ..Default::default()
        },
        ..Default::default()
    };
    for debug in [false, true] {
        if debug {
            options.flags |= spv::WriterFlags::DEBUG;
            options.debug_info = Some(spv::DebugInfo {
                source_code: HW_RAY_QUERY_WGSL,
                file_name: "hw_ray_query.wgsl".as_ref(),
                language: spv::SourceLanguage::WGSL,
            });
        }
        let words = spv::write_vec(&module, &info, &options, Some(&pipeline)).unwrap();
        eprintln!(
            "hw_ray_query.wgsl debug={debug} SPIR-V {} bytes",
            std::mem::size_of_val(&words[..])
        );
    }
}
