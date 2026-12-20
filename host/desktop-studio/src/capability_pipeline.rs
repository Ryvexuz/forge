//! Typed Layer-3 `CapabilityPipeline` backed by [`ProviderRegistry`] and [`CapabilityProvider`].
//!
//! Dispatches `AgentRequest` compute operations and multi-stage engineering workflows
//! (`CAD -> FEM -> Export`, `Scene -> RigidBody -> PathTrace -> Export`) to modular domain
//! providers under `src/providers/` with `live_link::SpatialFrame` unit conversions.

#[path = "providers/mod.rs"]
pub mod providers;

use std::collections::BTreeMap;
use std::path::Path;

use agent_api::{
    AgentError, AgentOperation, AgentRequest, AgentResponse, AgentSession, BackendDescriptor,
    BackendExecutionReport, CandidateComparisonMetrics, CapabilityRegistry, ComparisonReport,
    EnhancementMetrics, FidelityMode, JsonValue, ProviderRegistry, RenderMetrics, ResponsePayload,
};
use asset_db::{AssetId, AssetKind, sha256_hex};
use live_link::{LiveDocument, MaterialSpec, SpatialFrame};
use mediaio::denoise::{AovBuffer, DenoiseInput, ImageDenoiser, JointATrousDenoiser};
use mediaio::export_rgba_png_bytes;
use mediaio::upscale::{UpscaleAlgorithm, upscale_rgba32f};
use mediaio::visual_eval::{CropRegion, EvalImage, evaluate, extract_crop};
use path_tracer::integrator::{RenderParams, render_candidate};
use crate::studio_shell::{CadStudioState, SimStudioState, StudioSchema, studio_parameter_schemas};

pub use agent_api::{MAX_WASM_FUEL_CEILING, MAX_WASM_MEMORY_BYTES, MAX_WASM_PAYLOAD_BYTES};
pub use providers::physics::{
    RigidBodySimOutcome, default_rigid_settings, execute_real_rigid_body_sim,
    execute_real_rigid_body_sim_with_backend, execute_real_soft_body_nedo,
};
use providers::rendering::{
    build_agent_pt_scene, build_box_pt_scene, decode_hdr_frame, encode_hdr_frame,
    pack_vec3_rgba32f,
};
pub use providers::simulation::{
    FemEquilibrium, FemPipelineResult, MESH_CONVERGENCE_TOL_PCT, MeshComparison,
    check_cad_fem_mesh, check_fem_mesh, default_fem_config, execute_real_fem_nonlinear,
    execute_real_fem_solve, execute_real_fem_solve_with_spec, verify_fem_export,
};
pub use providers::studio_workflows::{
    AudioDspResult, CadCamDeliverableResult, CadPipelineResult, GeoPipelineResult,
    build_real_geo_level, default_brep_config, execute_occt_brep_cad_cam_bundle,
    execute_occt_brep_cad_gcode, execute_occt_brep_cad_solid, execute_real_audio_dsp_wav,
    execute_real_cad_cam_bundle, execute_real_cad_gcode, execute_real_cad_solid,
    execute_real_eda_board_fab_package, execute_real_eda_drc, execute_real_eda_gerber,
    execute_real_geo_deliverable,
};

#[derive(Debug, Clone)]
pub struct CadFemExportSpec {
    pub part_id: String,
    pub dims_mm: [f64; 3],
    pub material: MaterialSpec,
    pub tip_load_kn: f32,
}

#[derive(Debug, Clone)]
pub struct CadFemExportReport {
    pub body: live_link::BoundGameBody,
    pub part_id: String,
    pub volume_m3: f64,
    pub mass_kg: f64,
    pub step_bytes: usize,
    pub max_deflection_m: f64,
    pub beam_tip_deflection_m: f64,
    pub tet_max_deflection_m: f64,
    pub max_von_mises_pa: f64,
    pub fem_uri: String,
}

#[derive(Debug, Clone)]
pub struct ScenePhysicsRenderSpec {
    pub part_id: String,
    pub dims_mm: [f64; 3],
    pub material: MaterialSpec,
    pub drop_height_m: f64,
    pub physics_steps: usize,
    pub dt_s: f64,
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub seed: u64,
    pub denoise: bool,
}

#[derive(Debug, Clone)]
pub struct ScenePhysicsRenderReport {
    pub physics: RigidBodySimOutcome,
    pub png_bytes: Vec<u8>,
    pub png_sha256: String,
    pub render_uri: String,
}

fn publish_physics_frame(
    doc: &mut LiveDocument,
    spec: &ScenePhysicsRenderSpec,
    physics: RigidBodySimOutcome,
    png_bytes: Vec<u8>,
    part: AssetId,
) -> ScenePhysicsRenderReport {
    let png_sha256 = sha256_hex(&png_bytes);
    let render_uri = format!("renders/{}/physics_frame.png", spec.part_id);
    let mut meta = BTreeMap::new();
    meta.insert("engine".into(), "path-tracer+rigid-body".into());
    meta.insert("display".into(), color::reference::DISPLAY.into());
    meta.insert("view".into(), color::reference::VIEW.into());
    meta.insert("final_y_m".into(), format!("{:.6}", physics.final_y_m));
    let rid = doc
        .db
        .upsert(&render_uri, AssetKind::Texture, png_bytes.clone(), meta);
    let _ = doc.db.add_dependency(rid, part);
    ScenePhysicsRenderReport {
        physics,
        png_bytes,
        png_sha256,
        render_uri,
    }
}

fn local_part_name(id: &str) -> bool {
    let stem = id
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !stem.is_empty()
        && !id.ends_with(['.', ' '])
        && !id
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9"
                    | "\u{b9}" | "\u{b2}" | "\u{b3}"
                )
            })
        })
}

#[test]
fn cad_export_rejects_device_names_without_opening_them() {
    for name in [
        "", "..", "folder/plate", "folder\\plate", "stream:plate", "plate.", "plate ",
        "NUL", "prn.step", "CON .x", "conout$", "LPT9", "com1.part",
        "COM\u{b9}", "com\u{b2}.part", "LPT\u{b3}", "aux", "x\0y",
    ] {
        assert!(!local_part_name(name), "{name:?}");
    }
    for name in ["plate", "side panel", "COM10", "auxiliary", "part.v2"] {
        assert!(local_part_name(name), "{name:?}");
    }
}

/// Hold the old pair in a private sibling directory until both new files land.
/// Roll back reported I/O failures. This is not crash-atomic across two names.
fn write_cad_pair(out: &Path, part: &str, step: &[u8], json: &[u8]) -> Result<(), String> {
    use std::{
        fs,
        io::{self, Write},
    };

    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let dir = out.join(".cad-export");
    fs::create_dir(&dir).map_err(|e| format!("cannot stage {}: {e}", dir.display()))?;
    let files = [
        out.join(format!("{part}.step")),
        out.join("fem_solution.json"),
    ];
    let new = [dir.join("new.step"), dir.join("new.json")];
    let old = [dir.join("old.step"), dir.join("old.json")];
    let mut saved = [false; 2];
    let mut installed = [false; 2];
    let write = (|| -> io::Result<()> {
        for (path, bytes) in new.iter().zip([step, json]) {
            let mut file = fs::File::create_new(path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        for i in 0..2 {
            match fs::symlink_metadata(&files[i]) {
                Ok(m) if m.is_file() => {
                    fs::rename(&files[i], &old[i])?;
                    saved[i] = true;
                }
                Ok(_) => return Err(io::Error::other("expected regular output files")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        for i in 0..2 {
            fs::rename(&new[i], &files[i])?;
            installed[i] = true;
        }
        Ok(())
    })();

    if let Err(primary) = &write {
        let mut failures = Vec::new();
        for i in (0..2).rev() {
            if installed[i]
                && let Err(e) = fs::rename(&files[i], &new[i])
            {
                failures.push(e);
                continue;
            }
            if saved[i]
                && let Err(e) = fs::rename(&old[i], &files[i])
            {
                failures.push(e);
            }
        }
        if !failures.is_empty() {
            return Err(format!(
                "{primary}; rollback failed {failures:?}, retained {}",
                dir.display()
            ));
        }
    }
    // After commit, cleanup failure must not trigger a rollback of just the live state.
    for path in if write.is_ok() { old } else { new } {
        if let Err(e) = fs::remove_file(&path)
            && e.kind() != io::ErrorKind::NotFound
        {
            eprintln!("retained {}: {e}", path.display());
        }
    }
    if let Err(e) = fs::remove_dir(&dir) {
        eprintln!("retained {}: {e}", dir.display());
    }
    write.map_err(|e| e.to_string())
}

/// Typed Layer-3 host capability pipeline dispatching `AgentRequest` compute operations through
/// a deterministic `BTreeMap`-ordered [`ProviderRegistry`].
#[derive(Debug)]
pub struct CapabilityPipeline {
    registry: ProviderRegistry,
}

impl Default for CapabilityPipeline {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityPipeline {
    pub fn new() -> Self {
        Self {
            registry: providers::build_default_provider_registry(),
        }
    }

    pub fn provider_registry(&self) -> &ProviderRegistry {
        &self.registry
    }

    pub fn parameter_schemas(&self) -> Vec<StudioSchema> {
        studio_parameter_schemas()
    }

    /// Returns the canonical `v1` capability registry with honest backend maturity descriptors.
    pub fn capabilities(&self) -> CapabilityRegistry {
        CapabilityRegistry::v1_default()
    }

    /// Exports the deterministic machine-readable capability contract specification JSON.
    pub fn export_contract_spec_json(&self) -> Result<String, AgentError> {
        self.registry
            .export_contract_spec_json_pretty(&self.capabilities())
    }

    /// Resolves a backend descriptor deterministically:
    /// exact `requested_backend` match (error if unknown), else highest `BackendMaturity`
    /// tie-broken lexicographically by `backend_id`.
    pub fn resolve_backend(
        &self,
        registry: &CapabilityRegistry,
        capability_id: &str,
        requested_backend: Option<&str>,
    ) -> Result<BackendDescriptor, AgentError> {
        if self.registry.has_capability(capability_id) {
            return self
                .registry
                .select(capability_id, requested_backend)
                .map(|p| p.contract().backend.clone());
        }
        match requested_backend {
            Some(bid) => registry
                .find_backend(capability_id, bid)
                .cloned()
                .ok_or_else(|| {
                    AgentError::UnsupportedCapability(format!(
                        "backend '{bid}' not registered for capability '{capability_id}'"
                    ))
                }),
            None => registry
                .default_backend(capability_id)
                .cloned()
                .ok_or_else(|| {
                    AgentError::UnsupportedCapability(format!(
                        "capability '{capability_id}' has no registered default backend"
                    ))
                }),
        }
    }

    /// Dispatches a capability backend invocation directly through Desktop Studio's unified
    /// [`ProviderRegistry`] without constructing an external JSON request.
    /// With no backend specified the legacy helper spelling `default_dispatch` selects
    /// the default provider's sole action. Wire requests always require an advertised action.
    pub fn dispatch_backend(
        &self,
        session: &mut AgentSession,
        capability_id: impl Into<String>,
        backend_id: Option<&str>,
        action: impl Into<String>,
        params: BTreeMap<String, JsonValue>,
    ) -> Result<BackendExecutionReport, AgentError> {
        let capability_id = capability_id.into();
        let mut action = action.into();
        if backend_id.is_none() && action == "default_dispatch" {
            let actions = &self.registry.select(&capability_id, None)?.contract().actions;
            let [only] = actions.as_slice() else {
                return Err(AgentError::ValidationFailed(
                    "default provider requires an explicit action".into(),
                ));
            };
            action.clone_from(only);
        }
        let req = AgentRequest::new(
            "studio-dispatch",
            AgentOperation::InvokeBackend {
                capability_id,
                backend_id: backend_id.map(str::to_string),
                action,
                params,
            },
        );
        session.preflight_request(&req)?;
        match req.operation {
            AgentOperation::InvokeBackend {
                capability_id,
                backend_id,
                action,
                params,
            } => match self.execute_real_backend(
                session,
                false,
                capability_id,
                backend_id,
                action,
                params,
            )? {
                ResponsePayload::BackendCompleted(rep) => Ok(rep),
                other => Err(AgentError::ValidationFailed(format!(
                    "unexpected payload from InvokeBackend: {other:?}"
                ))),
            },
            _ => unreachable!(),
        }
    }

    /// Executes `CAD (brep-kernel mm/Z-up) -> SpatialFrame (m/Y-up) -> FEM (fem) -> Export (STEP + JSON)`.
    pub fn run_cad_fem_export(
        &self,
        doc: &mut LiveDocument,
        spec: &CadFemExportSpec,
        out_dir: &Path,
    ) -> Result<CadFemExportReport, String> {
        if doc.in_transaction() {
            return Err("finish the live transaction before exporting files".into());
        }
        doc.stage_update(|candidate| self.export_candidate(candidate, spec, out_dir))
    }

    fn export_candidate(
        &self,
        doc: &mut LiveDocument,
        spec: &CadFemExportSpec,
        out_dir: &Path,
    ) -> Result<CadFemExportReport, String> {
        let mut cad_state = CadStudioState {
            solid_kind_idx: 0,
            ..CadStudioState::default()
        };
        if doc.get_part(&spec.part_id).is_some_and(|p| p.simulation_owned) {
            return Err("cannot replace a simulation-owned part with CAD".into());
        }
        if !spec.tip_load_kn.is_finite() {
            return Err("tip load must be finite".into());
        }
        if !local_part_name(&spec.part_id) {
            return Err("expected a local CAD part name".into());
        }
        if doc.get_part(&spec.part_id).is_some_and(|p| p.geometry != live_link::PartGeometry::RectangularBox) {
            return Err("cannot replace an unsupported CAD shape with its bounding box".into());
        }
        let dims_fem_m = SpatialFrame::cad_brep()
            .convert_dimensions(SpatialFrame::fem_meters_yup(), spec.dims_mm)
            .map_err(|e| e.to_string())?;
        cad_state.fillet_r_m = 0.0;

        let cad_res = providers::studio_workflows::execute_real_cad_solid_for_part(
            &mut cad_state,
            doc,
            Some((&spec.part_id, spec.dims_mm)),
            spec.material.clone(),
        )?;
        let mut sim_state = SimStudioState {
            preset_idx: 0,
            load_kn: spec.tip_load_kn,
            stiffness_gpa: (spec.material.youngs_modulus_pa / 1.0e9) as f32,
            length_m: dims_fem_m[0] as f32,
            ..SimStudioState::default()
        };

        let fem_res = providers::simulation::solve_cad_candidate(
            &mut sim_state,
            doc,
            &spec.part_id,
            dims_fem_m,
            &spec.material,
        )?;

        let fem_rec = doc.db.get_by_uri(&fem_res.asset_uri).ok_or("missing FEM export")?;
        let body = doc.spawn_bound_game_body(&spec.part_id).map_err(|e| e.to_string())?;
        let report = CadFemExportReport {
            body,
            part_id: cad_res.part_id,
            volume_m3: cad_res.volume_m3,
            mass_kg: cad_res.mass_kg,
            step_bytes: cad_res.step_text.len(),
            max_deflection_m: fem_res.max_deflection_m,
            beam_tip_deflection_m: fem_res.beam_tip_deflection_m.ok_or("missing cantilever reference")?,
            tet_max_deflection_m: fem_res.tet_max_deflection_m,
            max_von_mises_pa: fem_res.max_von_mises_pa,
            fem_uri: fem_res.asset_uri,
        };
        write_cad_pair(
            out_dir, &report.part_id, cad_res.step_text.as_bytes(), &fem_rec.payload,
        )?;
        Ok(report)
    }

    /// Encode straight-alpha, scene-linear Rec.709 as a display PNG.
    pub fn export_aces_png(width: u32, height: u32, rgba32f: &[f32]) -> Result<Vec<u8>, String> {
        use color::boundary::{MAX_BUFFER_PIXELS, MAX_IMAGE_HEIGHT, MAX_IMAGE_WIDTH};
        use color::ocio::WorkingSpace;
        use color::ocio_lut::{create_aces_srgb_display_processor, rgba32f_to_rgba8_clamped};

        let (input, tail) = rgba32f.as_chunks::<4>();
        if !(1..=MAX_IMAGE_WIDTH).contains(&width)
            || !(1..=MAX_IMAGE_HEIGHT).contains(&height)
            || input.len() > MAX_BUFFER_PIXELS
            || input.len() != width as usize * height as usize
            || !tail.is_empty()
        {
            return Err("invalid scene-linear RGBA frame dimensions".into());
        }
        if input.iter().any(|p| !p.iter().all(|c| c.is_finite()) || !(0.0..=1.0).contains(&p[3])) {
            return Err("invalid scene-linear RGBA sample".into());
        }
        let mut display = input.to_vec();
        create_aces_srgb_display_processor(WorkingSpace::LinearSrgb)
            .and_then(|processor| processor.apply_rgba_f32(width, height, &mut display))
            .map_err(|e| format!("ACES still transform failed: {e}"))?;
        if !display.as_flattened().iter().all(|c| c.is_finite()) {
            return Err("non-finite ACES display sample".into());
        }
        // The view already includes the sRGB transfer. Quantize only once.
        export_rgba_png_bytes(width, height, rgba32f_to_rgba8_clamped(&display).as_flattened())
    }

    /// Executes `CAD -> SpatialFrame -> RigidBody -> PathTracer -> Denoise -> PNG Export`.
    pub fn run_scene_physics_pathtrace_export(
        &self,
        doc: &mut LiveDocument,
        spec: &ScenePhysicsRenderSpec,
        out_dir: &Path,
    ) -> Result<ScenePhysicsRenderReport, String> {
        let (physics, png_bytes, part) = self.physics_frame_png(doc, spec)?;
        std::fs::create_dir_all(out_dir).map_err(|e| e.to_string())?;
        std::fs::write(out_dir.join("render.png"), &png_bytes).map_err(|e| e.to_string())?;
        Ok(publish_physics_frame(doc, spec, physics, png_bytes, part))
    }

    /// Same pipeline as [`Self::run_scene_physics_pathtrace_export`], publishing the PNG into
    /// `doc` only (no file output). Used by the `dcc.physics_pathtrace_export` provider.
    pub fn render_scene_physics_png(
        &self,
        doc: &mut LiveDocument,
        spec: &ScenePhysicsRenderSpec,
    ) -> Result<ScenePhysicsRenderReport, String> {
        let (physics, png_bytes, part) = self.physics_frame_png(doc, spec)?;
        Ok(publish_physics_frame(doc, spec, physics, png_bytes, part))
    }

    fn physics_frame_png(
        &self,
        doc: &mut LiveDocument,
        spec: &ScenePhysicsRenderSpec,
    ) -> Result<(RigidBodySimOutcome, Vec<u8>, AssetId), String> {
        let rec = doc
            .publish_cad_part_in_frame(
                &spec.part_id,
                spec.dims_mm,
                SpatialFrame::cad_brep(),
                spec.material.clone(),
                8,
                12,
            )
            .map_err(|e| e.to_string())?;
        let body_desc = doc.spawn_game_body(&spec.part_id).map_err(|e| e.to_string())?;
        let physics = execute_real_rigid_body_sim(
            &body_desc,
            spec.drop_height_m,
            spec.physics_steps,
            spec.dt_s,
        )?;

        let scene = build_box_pt_scene(
            [0.0, physics.final_y_m, 0.0],
            body_desc.half_extents_m,
            [0.82, 0.45, 0.20],
            0.35,
            0.15,
            [0.0, 2.2, 4.5],
        )?;
        let render = render_candidate(
            &scene,
            RenderParams {
                width: spec.width,
                height: spec.height,
                spp: spec.spp,
                max_depth: 4,
                seed: spec.seed,
                allow_indirect: true,
            },
        );
        let mut rgba32f = pack_vec3_rgba32f(&render.radiance);
        if spec.denoise {
            let alb32f = pack_vec3_rgba32f(&render.albedo);
            let nrm32f = pack_vec3_rgba32f(&render.normal);
            let denoiser = JointATrousDenoiser::default();
            let denoised = denoiser
                .denoise(&DenoiseInput {
                    width: spec.width,
                    height: spec.height,
                    beauty_rgba32f: &rgba32f,
                    albedo: Some(AovBuffer::rgba32f(&alb32f)),
                    normal: Some(AovBuffer::rgba32f(&nrm32f)),
                    temporal_variance: None,
                    prev_denoised_rgba32f: None,
                })
                .map_err(|e| e.to_string())?;
            rgba32f = denoised.rgba32f;
        }
        let png_bytes = Self::export_aces_png(spec.width, spec.height, &rgba32f)?;
        Ok((physics, png_bytes, rec.asset_id))
    }

    /// Executes any `v1` `AgentRequest`, delegating protocol/L0 operations to `AgentSession` and
    /// routing compute operations directly through real domain engines & [`ProviderRegistry`].
    pub fn execute_agent_request(
        &self,
        session: &mut AgentSession,
        req: AgentRequest,
    ) -> AgentResponse {
        let req_id = req.request_id.clone();
        if let Err(err) = session.preflight_request(&req) {
            return AgentResponse::err(req_id, &err);
        }
        let dry_run = req.dry_run;
        match req.operation {
            AgentOperation::InvokeRender {
                output_uri,
                width,
                height,
                samples_per_pixel,
                aovs,
                seed,
            } => match self.execute_real_render(
                session,
                dry_run,
                output_uri,
                width,
                height,
                samples_per_pixel,
                aovs,
                seed,
            ) {
                Ok(payload) => AgentResponse::ok(req_id, payload),
                Err(err) => AgentResponse::err(req_id, &err),
            },
            AgentOperation::InvokeEnhancement {
                input_uri,
                output_uri,
                scale_factor,
                fidelity_mode,
                algorithm,
                denoise,
            } => match self.execute_real_enhancement(
                session,
                dry_run,
                input_uri,
                output_uri,
                scale_factor,
                fidelity_mode,
                algorithm,
                denoise,
            ) {
                Ok(payload) => AgentResponse::ok(req_id, payload),
                Err(err) => AgentResponse::err(req_id, &err),
            },
            AgentOperation::RunControlledComparison { spec } => {
                match self.execute_real_comparison(session, spec) {
                    Ok(payload) => AgentResponse::ok(req_id, payload),
                    Err(err) => AgentResponse::err(req_id, &err),
                }
            }
            AgentOperation::InvokeBackend {
                capability_id,
                backend_id,
                action,
                params,
            } => match self.execute_real_backend(
                session,
                dry_run,
                capability_id,
                backend_id,
                action,
                params,
            ) {
                Ok(payload) => AgentResponse::ok(req_id, payload),
                Err(err) => AgentResponse::err(req_id, &err),
            },
            _ => session.execute_request(req),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_real_render(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        output_uri: String,
        width: u32,
        height: u32,
        samples_per_pixel: u32,
        aovs: Vec<String>,
        seed: u64,
    ) -> Result<ResponsePayload, AgentError> {
        let scene = build_agent_pt_scene(session)
            .map_err(|e| AgentError::ValidationFailed(format!("path-tracer scene build: {e}")))?;
        let out = render_candidate(
            &scene,
            RenderParams {
                width,
                height,
                spp: samples_per_pixel,
                max_depth: 4,
                seed,
                allow_indirect: true,
            },
        );
        let beauty32f = pack_vec3_rgba32f(&out.radiance);
        let encoded = encode_hdr_frame(width, height, &beauty32f);
        let output_sha256 = sha256_hex(&encoded);
        let byte_len = encoded.len();

        if !dry_run {
            // Resolve the whole bundle before the first write. A new AOV in the
            // protocol must not be silently filled with beauty pixels here.
            let mut planes = Vec::new();
            for aov in &aovs {
                let plane = match aov.as_str() {
                    "albedo" => &out.albedo,
                    "normal" => &out.normal,
                    "beauty" | "radiance" => &out.radiance,
                    _ => return Err(AgentError::UnsupportedCapability(format!("unsupported aov '{aov}'"))),
                };
                planes.push((aov, plane));
            }
            let mut meta = BTreeMap::new();
            meta.insert("engine".into(), "path-tracer::render_candidate".into());
            meta.insert("width".into(), width.to_string());
            meta.insert("height".into(), height.to_string());
            meta.insert("spp".into(), samples_per_pixel.to_string());
            meta.insert("seed".into(), seed.to_string());
            let render_id = session.doc.db.upsert(
                output_uri.clone(),
                AssetKind::Texture,
                encoded,
                meta,
            );
            for (aov, aov_vec) in planes {
                let aov_bytes = encode_hdr_frame(width, height, &pack_vec3_rgba32f(aov_vec));
                let aov_id = session.doc.db.upsert(
                    format!("{output_uri}.aov.{aov}"),
                    AssetKind::Texture,
                    aov_bytes,
                    BTreeMap::new(),
                );
                let _ = session.doc.db.add_dependency(aov_id, render_id);
            }
        }

        Ok(ResponsePayload::RenderCompleted(RenderMetrics {
            output_uri,
            width,
            height,
            samples_per_pixel,
            seed,
            aovs_generated: aovs,
            output_sha256,
            byte_len,
            is_software_fallback: false,
            backend_label: "cpu:path-tracer::render_candidate".into(),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_real_enhancement(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        input_uri: String,
        output_uri: String,
        scale_factor: u32,
        fidelity_mode: FidelityMode,
        algorithm: String,
        denoise: bool,
    ) -> Result<ResponsePayload, AgentError> {
        let algo = match algorithm.to_ascii_lowercase().as_str() {
            "lanczos3" => UpscaleAlgorithm::Lanczos3,
            "mitchell" | "mitchell_netravali" => UpscaleAlgorithm::MitchellNetravali,
            "edge" | "edge_directed" => UpscaleAlgorithm::EdgeDirected,
            _ => return Err(AgentError::UnsupportedCapability(format!(
                "enhancement algorithm '{algorithm}' is not installed"
            ))),
        };
        let input_rec = session
            .doc
            .db
            .get_by_uri(&input_uri)
            .ok_or_else(|| AgentError::UnknownEntity(input_uri.clone()))?;
        let input_id = input_rec.id;
        let (in_w, in_h, mut buf) = decode_hdr_frame(&input_rec.payload)?;

        let out_w = in_w.saturating_mul(scale_factor);
        let out_h = in_h.saturating_mul(scale_factor);
        let cap = session
            .capabilities()
            .get("enhancement.upscale_or_enhance")
            .ok_or_else(|| {
                AgentError::UnsupportedCapability("enhancement.upscale_or_enhance".to_string())
            })?;
        if out_w > cap.resource_budget.max_resolution[0]
            || out_h > cap.resource_budget.max_resolution[1]
        {
            return Err(AgentError::BudgetExceeded(format!(
                "upscaled resolution {out_w}x{out_h} exceeds budget {}x{}",
                cap.resource_budget.max_resolution[0], cap.resource_budget.max_resolution[1]
            )));
        }

        if denoise {
            let alb = session
                .doc
                .db
                .get_by_uri(&format!("{input_uri}.aov.albedo"))
                .and_then(|r| decode_hdr_frame(&r.payload).ok())
                .filter(|(w, h, _)| *w == in_w && *h == in_h)
                .map(|(_, _, d)| d);
            let nrm = session
                .doc
                .db
                .get_by_uri(&format!("{input_uri}.aov.normal"))
                .and_then(|r| decode_hdr_frame(&r.payload).ok())
                .filter(|(w, h, _)| *w == in_w && *h == in_h)
                .map(|(_, _, d)| d);
            let denoiser = JointATrousDenoiser::default();
            let denoised = denoiser
                .denoise(&DenoiseInput {
                    width: in_w,
                    height: in_h,
                    beauty_rgba32f: &buf,
                    albedo: alb.as_deref().map(AovBuffer::rgba32f),
                    normal: nrm.as_deref().map(AovBuffer::rgba32f),
                    temporal_variance: None,
                    prev_denoised_rgba32f: None,
                })
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            buf = denoised.rgba32f;
        }

        if scale_factor > 1 {
            buf = upscale_rgba32f(&buf, in_w, in_h, out_w, out_h, algo, 1)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        }

        let encoded = encode_hdr_frame(out_w, out_h, &buf);
        let output_sha256 = sha256_hex(&encoded);

        if !dry_run {
            let mut meta = BTreeMap::new();
            meta.insert("engine".into(), "mediaio::upscale+denoise".into());
            meta.insert("algorithm".into(), algorithm.clone());
            meta.insert("fidelity_mode".into(), fidelity_mode.as_str().to_string());
            let out_id = session.doc.db.upsert(
                output_uri.clone(),
                AssetKind::Texture,
                encoded,
                meta,
            );
            let _ = session.doc.db.add_dependency(out_id, input_id);
        }

        Ok(ResponsePayload::EnhancementCompleted(EnhancementMetrics {
            input_uri,
            output_uri,
            output_width: out_w,
            output_height: out_h,
            fidelity_mode,
            algorithm,
            denoised: denoise,
            output_sha256,
        }))
    }

    fn execute_real_comparison(
        &self,
        session: &AgentSession,
        spec: agent_api::ControlledComparisonSpec,
    ) -> Result<ResponsePayload, AgentError> {
        let ref_rec = session
            .doc
            .db
            .get_by_uri(&spec.reference_uri)
            .ok_or_else(|| AgentError::UnknownEntity(spec.reference_uri.clone()))?;
        let (ref_w, ref_h, ref_f32) = decode_hdr_frame(&ref_rec.payload)?;
        let ref_full = EvalImage::from_linear_rgba32f(ref_w, ref_h, &ref_f32)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        let ref_eval = match spec.roi_crop {
            Some([x, y, width, height]) => extract_crop(
                &ref_full,
                CropRegion {
                    x,
                    y,
                    width,
                    height,
                },
            )
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?,
            None => ref_full,
        };

        let mut candidates = Vec::with_capacity(spec.candidate_uris.len());
        let mut all_passed = true;

        for cand_uri in &spec.candidate_uris {
            let cand_rec = session
                .doc
                .db
                .get_by_uri(cand_uri)
                .ok_or_else(|| AgentError::UnknownEntity(cand_uri.clone()))?;
            let (cand_w, cand_h, cand_f32) = decode_hdr_frame(&cand_rec.payload)?;
            let cand_full = EvalImage::from_linear_rgba32f(cand_w, cand_h, &cand_f32)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            let cand_eval = match spec.roi_crop {
                Some([x, y, width, height]) => extract_crop(
                    &cand_full,
                    CropRegion {
                        x,
                        y,
                        width,
                        height,
                    },
                )
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?,
                None => cand_full,
            };

            let vm = evaluate(&ref_eval, &cand_eval)
                .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
            let all_metrics = [
                ("rmse", vm.rmse),
                ("psnr_db", vm.psnr_db.min(99.0)),
                ("ssim", vm.ssim),
                ("ms_ssim", vm.ms_ssim),
                ("edge_similarity", vm.gradient_similarity),
                ("gradient_similarity", vm.gradient_similarity),
                ("ciede2000", vm.ciede2000_mean),
                ("silhouette_iou", vm.silhouette_iou),
            ];

            let mut computed = BTreeMap::new();
            if spec.metrics.is_empty() {
                for (k, v) in all_metrics {
                    computed.insert(k.to_string(), v);
                }
            } else {
                for name in &spec.metrics {
                    let Some((_, val)) = all_metrics.iter().find(|(k, _)| *k == name) else {
                        return Err(AgentError::ValidationFailed(format!(
                            "unsupported comparison metric '{name}'"
                        )));
                    };
                    computed.insert(name.clone(), *val);
                }
            }

            let mut failed_checks = Vec::new();
            for (metric_name, &threshold) in &spec.pass_thresholds {
                let Some(&val) = computed.get(metric_name) else {
                    failed_checks.push(format!("missing metric {metric_name}"));
                    continue;
                };
                let lower_better = matches!(metric_name.as_str(), "rmse" | "ciede2000");
                let ok = if lower_better {
                    val <= threshold
                } else {
                    val >= threshold
                };
                if !ok {
                    failed_checks.push(format!(
                        "{metric_name} {val:.4} failed threshold {threshold:.4}"
                    ));
                }
            }
            let passed = failed_checks.is_empty();
            if !passed {
                all_passed = false;
            }
            candidates.push(CandidateComparisonMetrics {
                candidate_uri: cand_uri.clone(),
                metrics: computed,
                passed,
                failed_checks,
            });
        }

        Ok(ResponsePayload::ComparisonCompleted(ComparisonReport {
            comparison_id: spec.comparison_id,
            reference_uri: spec.reference_uri,
            locked_seed: spec.locked_seed,
            fidelity_mode: spec.fidelity_mode,
            candidates,
            all_passed,
        }))
    }

    fn execute_real_backend(
        &self,
        session: &mut AgentSession,
        dry_run: bool,
        capability_id: String,
        requested_backend: Option<String>,
        action: String,
        params: BTreeMap<String, JsonValue>,
    ) -> Result<ResponsePayload, AgentError> {
        let provider = self
            .registry
            .select(&capability_id, requested_backend.as_deref())?;
        let contract = provider.contract();
        if !contract.actions.contains(&action) {
            return Err(AgentError::UnsupportedCapability(format!(
                "unknown action for {}/{}; expected one of: {}",
                contract.capability_id, contract.backend_id, contract.actions.join(", ")
            )));
        }
        let validated = contract.validate(&params)?;
        let outcome = provider.execute_in_session(session, dry_run, &validated)?;
        Ok(ResponsePayload::BackendCompleted(outcome.into_report(action)))
    }
}
