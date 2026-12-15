//! Exercise the hardware shader even when the only adapter is software Vulkan.

use gpu::compute_rt::HW_RAY_QUERY_WGSL;
use wgpu::naga::{
    ShaderStage,
    back::spv,
    front::wgsl,
    proc::{BoundsCheckPolicies, BoundsCheckPolicy},
    valid::{Capabilities, ValidationFlags, Validator},
};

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
        assert_eq!(words[0], 0x0723_0203);
        eprintln!(
            "hw_ray_query.wgsl debug={debug} SPIR-V {} bytes",
            std::mem::size_of_val(&words[..])
        );
    }
}
