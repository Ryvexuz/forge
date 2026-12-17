//! `rendering.invoke_headless/embree4` with `denoise_mode`: real Intel Embree 4.5.0 tracing plus
//! Intel OIDN 2.5.1 CPU denoising on Linux.
//!
//! The OIDN/Embree E2E fails closed: it only skips when neither SDK is configured or staged
//! (no `FORGE_NATIVE_ROOT` / `FORGE_*_DIR` and nothing under `shared/native`). Once either SDK
//! resolves, any load or execution failure is a test failure.
#![cfg(target_os = "linux")]

use std::collections::BTreeMap;

use agent_api::{
    AgentOperation, AgentRequest, AgentSession, BackendExecutionReport, JsonValue, PolicyBudget,
    ResponsePayload, ResponseStatus,
};
use desktop_studio::CapabilityPipeline;
use desktop_studio::capability_pipeline::providers::rendering::HDR_FRAME_MAGIC;
use foundation::native::{NativeLib, resolve_from_manifest_or_cwd};

const W: i64 = 64;
const H: i64 = 48;

fn scene_session(pipe: &CapabilityPipeline) -> AgentSession {
    let mut sess = AgentSession::new(PolicyBudget::default());
    for (i, (id, pos, scale)) in [
        ("hero", [0.0, 0.5, 0.0], [1.0, 1.0, 1.0]),
        ("left", [-1.4, 0.35, -0.6], [0.7, 0.7, 0.7]),
        ("right", [1.3, 0.6, 0.4], [0.5, 1.2, 0.5]),
    ]
    .into_iter()
    .enumerate()
    {
        let op = AgentOperation::ConfigureScene {
            entity_id: id.into(),
            role: "prop".into(),
            position: pos,
            scale,
            rotation_deg: [0.0, 0.0, 0.0],
            visible: true,
        };
        let r = pipe.execute_agent_request(&mut sess, AgentRequest::new(format!("s{i}"), op));
        assert_eq!(r.status, ResponseStatus::Ok, "{:?}", r.error);
    }
    sess
}

fn render(
    pipe: &CapabilityPipeline,
    sess: &mut AgentSession,
    backend: &str,
    spp: i64,
    denoise_mode: Option<&str>,
    uri: &str,
) -> Result<(BackendExecutionReport, Vec<f32>), String> {
    let mut params = BTreeMap::new();
    params.insert("width".into(), JsonValue::Int(W));
    params.insert("height".into(), JsonValue::Int(H));
    params.insert("samples_per_pixel".into(), JsonValue::Int(spp));
    params.insert("seed".into(), JsonValue::Int(7));
    params.insert("output_uri".into(), JsonValue::String(uri.into()));
    // The legacy headless scene is unlit (black); opt into the sky + sun so the 2-spp beauty
    // carries real Monte Carlo noise.
    params.insert("sky_lighting".into(), JsonValue::Bool(true));
    if let Some(mode) = denoise_mode {
        params.insert("denoise_mode".into(), JsonValue::String(mode.into()));
    }
    let req = AgentRequest::new(
        uri,
        AgentOperation::InvokeBackend {
            capability_id: "rendering.invoke_headless".into(),
            backend_id: Some(backend.into()),
            action: "trace_rt_scene".into(),
            params,
        },
    );
    let decoded = AgentRequest::from_json(&req.to_json().unwrap()).unwrap();
    let resp = pipe.execute_agent_request(sess, decoded);
    if resp.status != ResponseStatus::Ok {
        return Err(format!("{:?}", resp.error));
    }
    let Some(ResponsePayload::BackendCompleted(rep)) = resp.payload else {
        return Err("unexpected payload".into());
    };
    let record = sess.doc.db.get_by_uri(uri).expect("rendered HDR asset");
    assert_eq!(rep.details["sha256"], asset_db::sha256_hex(&record.payload));
    let payload = &record.payload;
    assert_eq!(&payload[0..8], HDR_FRAME_MAGIC);
    assert_eq!(
        u32::from_le_bytes(payload[8..12].try_into().unwrap()),
        W as u32
    );
    assert_eq!(
        u32::from_le_bytes(payload[12..16].try_into().unwrap()),
        H as u32
    );
    let (words, rest) = payload[16..].as_chunks::<4>();
    assert!(rest.is_empty(), "HDR payload must be whole f32 words");
    let px: Vec<f32> = words.iter().map(|b| f32::from_le_bytes(*b)).collect();
    assert_eq!(px.len(), (W * H * 4) as usize);
    Ok((rep, px))
}

/// Mean squared RGB error against `reference`.
fn mse(img: &[f32], reference: &[f32]) -> f64 {
    let mut sum = 0.0_f64;
    for (a, b) in img
        .as_chunks::<4>()
        .0
        .iter()
        .zip(reference.as_chunks::<4>().0)
    {
        for c in 0..3 {
            let d = f64::from(a[c]) - f64::from(b[c]);
            sum += d * d;
        }
    }
    sum / (img.len() / 4 * 3) as f64
}

/// Mean squared 4-neighbour Laplacian of luminance: high-frequency (noise) energy.
fn laplacian_energy(img: &[f32]) -> f64 {
    let (w, h) = (W as usize, H as usize);
    let lum = |x: usize, y: usize| {
        let p = &img[(y * w + x) * 4..];
        0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
    };
    let mut sum = 0.0;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let l = 4.0 * lum(x, y) - lum(x - 1, y) - lum(x + 1, y) - lum(x, y - 1) - lum(x, y + 1);
            sum += l * l;
        }
    }
    sum / ((w - 2) * (h - 2)) as f64
}

/// `true` when the SDK resolves (it must then work), `false` only when genuinely absent.
fn sdk_staged(lib: NativeLib, env_names: &[&str]) -> bool {
    match resolve_from_manifest_or_cwd(lib, Some(env!("CARGO_MANIFEST_DIR"))) {
        Ok(_) => true,
        Err(e) => {
            for name in env_names {
                assert!(
                    std::env::var_os(name).is_none(),
                    "{name} set but {lib:?} unresolved: {e}"
                );
            }
            eprintln!("SKIP: {lib:?} SDK not staged (run scripts/stage_linux_native.py): {e}");
            false
        }
    }
}

#[test]
fn embree4_oidn_cpu_denoise_reduces_variance_of_2spp_beauty() {
    let embree = sdk_staged(
        NativeLib::Embree,
        &[
            "FORGE_NATIVE_ROOT",
            "FORGE_EMBREE_DIR",
            "BROADSWORD_EMBREE_DIR",
        ],
    );
    let oidn = sdk_staged(
        NativeLib::Oidn,
        &["FORGE_NATIVE_ROOT", "FORGE_OIDN_DIR", "BROADSWORD_OIDN_DIR"],
    );
    if !embree && !oidn {
        return;
    }
    assert!(
        embree && oidn,
        "partial native staging: embree={embree} oidn={oidn}; stage both SDKs"
    );

    let pipe = CapabilityPipeline::new();
    let mut sess = scene_session(&pipe);

    let (raw_rep, raw) =
        render(&pipe, &mut sess, "embree4", 2, None, "renders/raw2.hdr").expect("raw 2-spp");
    let (den_rep, den) = render(
        &pipe,
        &mut sess,
        "embree4",
        2,
        Some("oidn_cpu"),
        "renders/oidn2.hdr",
    )
    .expect("oidn_cpu 2-spp");
    let (_, reference) = render(&pipe, &mut sess, "embree4", 64, None, "renders/ref64.hdr")
        .expect("64-spp reference");

    for rep in [&raw_rep, &den_rep] {
        assert_eq!(rep.backend_id, "embree4");
        assert_eq!(rep.details["active_backend"], "Intel Embree 4.5.0 CPU");
    }
    assert_eq!(raw_rep.details["denoiser"], "none");
    assert_eq!(den_rep.details["denoiser"], "oidn_cpu");
    assert!(
        den.iter().all(|v| v.is_finite()),
        "denoised HDR must be finite"
    );
    assert!(raw.iter().all(|v| v.is_finite()));
    assert_ne!(raw_rep.details["sha256"], den_rep.details["sha256"]);

    let (mse_raw, mse_den) = (mse(&raw, &reference), mse(&den, &reference));
    let (hf_raw, hf_den, hf_ref) = (
        laplacian_energy(&raw),
        laplacian_energy(&den),
        laplacian_energy(&reference),
    );
    eprintln!(
        "MSE vs 64spp: raw={mse_raw:.6} oidn={mse_den:.6}; HF energy raw={hf_raw:.6} oidn={hf_den:.6} ref={hf_ref:.6}"
    );
    assert!(
        mse_raw > 0.0 && hf_raw > 0.0,
        "2-spp beauty must carry measurable noise"
    );
    assert!(
        mse_den < 0.5 * mse_raw,
        "OIDN must halve error vs 64-spp reference: {mse_den} vs {mse_raw}"
    );
    assert!(
        hf_den < 0.5 * hf_raw,
        "OIDN must halve high-frequency variance: {hf_den} vs {hf_raw}"
    );

    // Explicit `none` stays byte-identical to the default (omitted) path.
    let (none_rep, none_px) = render(
        &pipe,
        &mut sess,
        "embree4",
        2,
        Some("none"),
        "renders/none2.hdr",
    )
    .expect("explicit none");
    assert_eq!(none_rep.details["sha256"], raw_rep.details["sha256"]);
    assert_eq!(none_px, raw);
}

#[test]
fn atrous_and_auto_modes_denoise_and_unknown_mode_is_rejected() {
    // Built-in a-trous runs everywhere on the StudioBvh backend (no native SDK needed).
    let pipe = CapabilityPipeline::new();
    let mut sess = scene_session(&pipe);
    let (raw_rep, raw) = render(
        &pipe,
        &mut sess,
        "studio_bvh",
        2,
        None,
        "renders/bvh_raw.hdr",
    )
    .expect("raw");
    let (at_rep, at) = render(
        &pipe,
        &mut sess,
        "studio_bvh",
        2,
        Some("atrous"),
        "renders/bvh_at.hdr",
    )
    .expect("atrous");
    assert_eq!(raw_rep.details["denoiser"], "none");
    assert_eq!(at_rep.details["denoiser"], "atrous");
    assert!(at.iter().all(|v| v.is_finite()));
    assert!(laplacian_energy(&at) < 0.5 * laplacian_energy(&raw));

    let (auto_rep, auto) = render(
        &pipe,
        &mut sess,
        "studio_bvh",
        2,
        Some("auto"),
        "renders/bvh_auto.hdr",
    )
    .expect("auto");
    assert!(
        ["atrous", "oidn_cpu", "oidn_cuda"].contains(&auto_rep.details["denoiser"].as_str()),
        "auto picked {}",
        auto_rep.details["denoiser"]
    );
    assert!(auto.iter().all(|v| v.is_finite()));
    assert!(laplacian_energy(&auto) < laplacian_energy(&raw));

    let err = render(
        &pipe,
        &mut sess,
        "studio_bvh",
        2,
        Some("bilateral"),
        "renders/bad.hdr",
    )
    .unwrap_err();
    assert!(err.contains("denoise_mode"), "unexpected error: {err}");
}
