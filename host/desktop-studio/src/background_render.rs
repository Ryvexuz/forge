//! Freeze the submitted beauty scene on the caller. Workers own all inputs and never load a demo.
use crate::{
    DesktopStudioApp, SourceMesh, ViewportAovMode, ViewportQualityMode, VisBufferSceneSource,
    app::frame::sun_preset, background_jobs::BackgroundJobContext, live_viewport, model_editor,
};
use gpu::{
    compute_rt::{GpuPathTracer, cpu_trace_scene_with_options},
    rt_types::{
        GpuHdriEnvMap, GpuLut3D, GpuRtMaterial, RayTracingBackend, RtCamera, RtEnvironment,
        RtRenderOptions, RtRenderParams, RtScene, RtToneMapMode,
    },
};
use std::{fs, path::PathBuf};

struct Snapshot {
    source: String,
    scene: RtScene,
    camera: RtCamera,
    env: RtEnvironment,
    hdri: Option<GpuHdriEnvMap>,
    lut: Option<GpuLut3D>,
    options: RtRenderOptions,
}

fn mesh_scene(mesh: &SourceMesh) -> Result<RtScene, String> {
    let count = mesh.positions.len();
    if mesh.normals.len() != count
        || mesh.colors.len() != count
        || mesh.indices.is_empty()
        || mesh.indices.len() > 500_000
        || mesh
            .positions
            .iter()
            .chain(&mesh.normals)
            .chain(&mesh.colors)
            .flatten()
            .any(|x| !x.is_finite())
    {
        return Err("missing, invalid or oversized preview geometry".into());
    }
    let mut scene = RtScene::new();
    for face in &mesh.indices {
        let [a, b, c] = face.map(|x| x as usize);
        if [a, b, c].iter().any(|&i| i >= count) {
            return Err("invalid preview index".into());
        }
        // The preview mesh has vertex colors. The RT diffuse material is constant per face.
        let color = std::array::from_fn(|k| {
            (mesh.colors[a][k] + mesh.colors[b][k] + mesh.colors[c][k]) / 3.
        });
        let material = if scene
            .materials
            .last()
            .is_some_and(|m| m.base_color == color)
        {
            (scene.materials.len() - 1) as u32
        } else {
            scene.add_material(GpuRtMaterial::diffuse(color))
        };
        scene.add_triangle_with_normals(
            mesh.positions[a],
            mesh.positions[b],
            mesh.positions[c],
            mesh.normals[a],
            mesh.normals[b],
            mesh.normals[c],
            material,
        );
    }
    Ok(scene)
}

impl Snapshot {
    fn capture(app: &DesktopStudioApp, width: u32, height: u32, spp: u32) -> Result<Self, String> {
        let inspector = &app.viewport_inspector;
        let light = &inspector.lighting;
        if app.showing_game()
            || app.showing_fem()
            || app.playtest.is_some()
            || inspector.aov_mode != ViewportAovMode::Beauty
        {
            return Err("background jobs support the 3D beauty view only".into());
        }
        let (source, scene, camera, env, hdri, lut) =
            if inspector.quality_mode == ViewportQualityMode::PathTraced {
                if app.vis_scene_source == VisBufferSceneSource::ImportedMesh {
                    return Err("return to Preview to render the active mesh".into());
                }
                let live = app
                    .live_viewport
                    .as_ref()
                    .ok_or("no active path-traced scene")?;
                let scene = live_viewport::freeze_scene(
                    &live.rt_scene,
                    &live.scene_objects,
                    &live.base_emissions,
                    inspector,
                )?;
                let env = RtEnvironment {
                    hdri_intensity: light.hdri_intensity,
                    hdri_rotation_rad: light.hdri_rotation_rad,
                    ..live.env
                };
                (
                    "live".into(),
                    scene,
                    live_viewport::orbit_to_rt_camera(&inspector.camera),
                    env,
                    Some(live.hdri.clone()),
                    light.aces_ocio_enabled.then(|| live.aces_lut.clone()),
                )
            } else {
                if !app.adaptive_enabled
                    || app.adaptive_viz != crate::AdaptiveVizMode::LitGi
                    || app.active_instanced_scene.is_some()
                    || app.hero_mesh_active
                {
                    return Err("unsupported preview source for background rendering".into());
                }
                let (source, scene) = match app.vis_scene_source {
                    VisBufferSceneSource::ImportedMesh if app.model_visible => {
                        let model = app.model.as_ref().ok_or("missing editable model")?;
                        let hash = asset_db::sha256_hex(model.serialize().as_bytes());
                        (
                            format!("model model_sha256={hash}"),
                            mesh_scene(&model_editor::world_mesh(model)?)?,
                        )
                    }
                    VisBufferSceneSource::Terrain if app.placed_entities.is_empty() => {
                        ("terrain".into(), mesh_scene(&app.mutable_grid.mesh)?)
                    }
                    _ => {
                        return Err(
                            "background render cannot represent imported assets or level entities"
                                .into(),
                        );
                    }
                };
                let view = app.compute_camera_view();
                let mut camera =
                    RtCamera::look_at([0.; 3], view.forward, [0., 1., 0.], view.fov_y_rad, 0., 1.);
                camera.origin = view.eye;
                let preset =
                    sun_preset(app.active_biome, app.sun_angle_idx).ok_or("unknown sun preset")?;
                let env = RtEnvironment {
                    enabled: true,
                    zenith: preset.sky_col,
                    horizon: preset.sky_col,
                    sun_enabled: true,
                    sun_dir: preset.dir,
                    sun_radiance: preset.sun_col.map(|x| x * light.light_intensity),
                    ..RtEnvironment::default()
                };
                let lut = if light.aces_ocio_enabled {
                    Some(live_viewport::load_or_bake_aces_lut3d(None)?.0)
                } else {
                    None
                };
                (
                    format!("{source} shading=diffuse-face-average sun={}", preset.label),
                    scene,
                    camera,
                    env,
                    None,
                    lut,
                )
            };
        let v = foundation::vec::Vec3::from_array;
        let basis = v(camera.forward).cross(v(camera.up)).dot(v(camera.right));
        if !(0.999..=1.001).contains(&basis)
            || scene.triangles.is_empty()
            || scene
                .triangles
                .iter()
                .any(|t| t.material_id as usize >= scene.materials.len())
            || !camera
                .origin
                .iter()
                .chain(&camera.forward)
                .chain(&camera.up)
                .chain(&camera.right)
                .all(|x| x.is_finite())
            || !(0.001..std::f32::consts::PI).contains(&camera.fov_y_rad)
            || ![
                camera.aperture_radius,
                camera.focus_distance,
                light.exposure_ev,
                light.white_balance_k,
                light.light_intensity,
                env.hdri_rotation_rad,
                env.hdri_intensity,
            ]
            .iter()
            .all(|x| x.is_finite())
        {
            return Err("invalid background scene, camera or light".into());
        }
        let options = RtRenderOptions {
            params: RtRenderParams {
                width,
                height,
                samples_per_dispatch: spp,
                sample_offset: 0,
                max_bounces: 4,
                base_seed: 777,
                reset_accum: true,
                exposure_scale: 1.,
                tone_map: if lut.is_some() {
                    RtToneMapMode::Lut3D
                } else {
                    RtToneMapMode::AcesFilmic
                },
                readback_hdr: false,
            },
            exposure_ev: light.exposure_ev,
            white_balance_temp_k: light.white_balance_k,
            white_balance_tint: 0.,
            output_aovs: false,
            readback_display: true,
        };
        Ok(Self {
            source,
            scene,
            camera,
            env,
            hdri,
            lut,
            options,
        })
    }

    fn render(
        mut self,
        ctx: BackgroundJobContext,
        cpu: bool,
        out_path: Option<PathBuf>,
    ) -> Result<String, String> {
        let check = || {
            if ctx.is_cancelled() {
                Err("cancelled")
            } else {
                Ok(())
            }
        };
        check()?;
        let RtRenderParams {
            width,
            height,
            samples_per_dispatch: spp,
            tone_map,
            ..
        } = self.options.params;
        ctx.set_progress(0.1, format!("rendering {}", self.source));
        let (rgba, backend) = if cpu {
            let output = cpu_trace_scene_with_options(
                &mut self.scene,
                &self.camera,
                &self.env,
                self.hdri.as_ref(),
                self.lut.as_ref(),
                &self.options,
            )
            .map_err(|e| format!("CPU reference: {e}"))?;
            (
                output.display_rgba8,
                "renderer=cpu-reference adapter=none fallback=false".into(),
            )
        } else {
            let mut tracer = GpuPathTracer::with_rt_backend(RayTracingBackend::Auto)
                .map_err(|e| e.to_string())?;
            tracer
                .set_lut3d(self.lut.as_ref())
                .map_err(|e| e.to_string())?;
            tracer
                .set_hdri_env(self.hdri.as_ref())
                .map_err(|e| e.to_string())?;
            tracer
                .upload_scene(&mut self.scene)
                .map_err(|e| e.to_string())?;
            let mut rgba = Vec::new();
            for s in 0..spp {
                check()?;
                self.options.params.samples_per_dispatch = 1;
                self.options.params.sample_offset = s;
                self.options.params.reset_accum = s == 0;
                self.options.readback_display = s + 1 == spp;
                rgba = tracer
                    .render_with_options(&self.camera, &self.env, &self.options)
                    .map_err(|e| e.to_string())?
                    .display_rgba8;
                ctx.set_progress(
                    0.15 + 0.8 * ((s + 1) as f32 / spp as f32),
                    format!("sample {}/{spp}", s + 1),
                );
            }
            let backend = format!(
                "renderer={:?} backend={} adapter={:?} fallback={}",
                tracer.active_rt_backend(),
                tracer.backend_label(),
                tracer.adapter_name(),
                tracer.is_software_fallback()
            );
            (rgba, backend)
        };
        check()?;
        let png = mediaio::export_rgba_png_bytes(width, height, &rgba)?;
        let digest = asset_db::sha256_hex(&png);
        check()?;
        if let Some(path) = out_path {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            // Publish the entire PNG or fail without replacing a file created since submission.
            use std::{
                io::Write,
                sync::atomic::{AtomicU64, Ordering},
            };
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let tmp = path.with_file_name(format!(
                ".bg-{}-{}.tmp",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let mut file = fs::File::create_new(&tmp).map_err(|e| e.to_string())?;
            let publish = (|| -> Result<(), String> {
                file.write_all(&png)
                    .and_then(|()| file.sync_all())
                    .map_err(|e| e.to_string())?;
                drop(file);
                check()?;
                fs::hard_link(&tmp, &path)
                    .map_err(|e| format!("publish bg PNG {}: {e}", path.display()))
            })();
            let cleanup = fs::remove_file(&tmp);
            publish?;
            cleanup.map_err(|e| format!("PNG published but staging cleanup failed: {e}"))?;
        }
        Ok(format!(
            "completed {width}x{height}@{spp}spp source={} triangles={} textures={} {backend} color={tone_map:?} camera={:?} png_sha256={digest}",
            self.source,
            self.scene.triangles.len(),
            self.scene.texture_atlas.len(),
            self.camera
        ))
    }
}

impl DesktopStudioApp {
    /// Submit an owned scene to the GPU job pool. The worker survives viewport closure.
    /// An output must be a new path on a filesystem supporting hard links.
    pub fn spawn_background_render_job(
        &mut self,
        width: u32,
        height: u32,
        spp: u32,
        out_png_path: Option<PathBuf>,
    ) -> Result<u64, String> {
        self.enqueue_render(width, height, spp, out_png_path, false)
    }

    /// Explicit serial reference renderer. No GPU or automatic backend substitution.
    /// An output must be a new path on a filesystem supporting hard links.
    pub fn spawn_background_cpu_render_job(
        &mut self,
        width: u32,
        height: u32,
        spp: u32,
        out_png_path: Option<PathBuf>,
    ) -> Result<u64, String> {
        self.enqueue_render(width, height, spp, out_png_path, true)
    }

    fn enqueue_render(
        &mut self,
        width: u32,
        height: u32,
        spp: u32,
        path: Option<PathBuf>,
        cpu: bool,
    ) -> Result<u64, String> {
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || !(1..=4096).contains(&spp)
            || width * height > 16_777_216
            || (cpu && (width * height) as u64 * spp as u64 > 4_194_304)
        {
            return Err("invalid or oversized render dimensions or sample count".into());
        }
        if let Some(out) = &path
            && (out.file_name().is_none() || out.try_exists().map_err(|e| e.to_string())?)
        {
            return Err("background output requires a new file".into());
        }
        let snapshot = Snapshot::capture(self, width, height, spp)?;
        let id = self
            .bg_pool
            .spawn_job(format!("bg-rt-{width}x{height}@{spp}spp"), move |ctx| {
                snapshot.render(ctx, cpu, path)
            })?;
        self.viewport_inspector.background_jobs = self.bg_pool.snapshot();
        Ok(id)
    }
}

#[test]
fn background_snapshot_cancel_is_not_a_successful_publication() {
    use std::sync::mpsc;
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.set_viewport_lighting(None, None, Some(false));
    app.run_script_text("model_new").unwrap();
    let snapshot = Snapshot::capture(&app, 32, 32, 1).unwrap();
    let (ready, waiting) = mpsc::channel();
    let id = app
        .bg_pool
        .spawn_job("queued", move |ctx| {
            waiting.recv().unwrap();
            snapshot.render(ctx, true, None)
        })
        .unwrap();
    let job = app.bg_pool.take_job(id).unwrap();
    job.request_cancel();
    ready.send(()).unwrap();
    let status = job.wait();
    assert!(
        status.completed && !status.succeeded && status.summary.contains("cancelled"),
        "{status:?}"
    );
}
