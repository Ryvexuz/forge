//! The judge of cleaned pictures says what NVIDIA's own program says, and what the tracer tells a cleaner
//! about its pictures is true.

use gpu::compute_rt::{RayTracingBackend, RtCamera};
use mediaio::denoise::{AovBuffer, DenoiseInput, OidnConfig, OidnDenoiser, OidnDevicePreference};
use path_tracer::camera::ThinLensCamera;
use path_tracer::math::Vec3;
use path_tracer::usd_rt::{
    DenoiserMode, PreparedRtScene, RenderBackend, RenderSession, RtJobParams,
};

mod film;
#[path = "film/judge.rs"]
mod judge;
#[path = "film/stages.rs"]
#[expect(dead_code, reason = "`examples/cleaning.rs` uses the rest")]
mod stages;

/// The numbers come from `FLIP.h` as NVIDIA publishes it, compiled and run on the same two pictures.
#[test]
fn flip_answers_like_the_one_of_nvidia() {
    let (wide, high) = (64, 48);
    let mut truth = Vec::new();
    let mut other = Vec::new();
    for y in 0..high {
        for x in 0..wide {
            let red = ((x * 7 + y * 3) % 32) as f32 / 31.0;
            let green = ((x / 8 + y / 8) % 2) as f32;
            let blue = y as f32 / 47.0;
            truth.push([red, green, blue]);
            other.push([
                red,
                if (21..30).contains(&x) { 0.5 } else { green },
                if (y * wide + x) % 5 == 0 { 0.0 } else { blue },
            ]);
        }
    }
    let map = judge::flip(&truth, &other, wide);
    assert!(
        (judge::mean(&map) - 0.328344).abs() < 2e-6,
        "{}",
        judge::mean(&map)
    );
    for (at, theirs) in [
        (0, 0.019062),
        (100, 0.024717),
        (777, 0.245329),
        (1500, 0.678945),
        (1559, 0.351539),
        (2500, 0.317046),
        (3071, 0.270082),
    ] {
        assert!(
            (map[at] - theirs).abs() < 5e-6,
            "pixel {at}: {} against {theirs}",
            map[at]
        );
    }
    assert_eq!(judge::mean(&judge::flip(&truth, &truth, wide)), 0.0);
    assert_eq!(judge::off_by(&truth, &truth, 0.01), 0.0);
}

/// A shot of `film` as a film job gets it.
fn job_scene(shot: film::Shot, camera: ThinLensCamera) -> PreparedRtScene {
    PreparedRtScene {
        scene_id: 1,
        triangle_count: shot.scene.triangles.len(),
        rt_scene: shot.scene,
        camera,
        env: shot.env,
        hdri_dome: None,
        gpu_hdri: None,
        bounds_min: [-2.0, 0.0, -2.0],
        bounds_max: [2.0, 1.0, 2.0],
        prototype_count: 0,
        instance_count: 0,
        authored_camera_count: 1,
        authored_light_count: 1,
        active_light_count: 1,
        up_axis: "Y".into(),
        scene_scale: 1.0,
        usd_backend: String::new(),
        usd_selection_reason: String::new(),
        usd_load_ms: 0.0,
        scene_prep_ms: 0.0,
        bvh_prep_ms: 0.0,
    }
}

/// The page of text through a lens: what is out of focus has noise in its colours and normals as well,
/// and the cleaner must hear so, or it keeps that noise.
#[test]
fn a_lens_makes_the_helpers_noisy_and_the_cleaner_hears_so() {
    let cleaner = match OidnDenoiser::discover(OidnConfig {
        device: OidnDevicePreference::Cpu,
        ..OidnConfig::default()
    }) {
        Ok(cleaner) => cleaner,
        Err(e) => {
            assert!(
                std::env::var_os("FORGE_NATIVE_ROOT").is_none(),
                "set, but: {e}"
            );
            eprintln!("without Open Image Denoise: {e}");
            return;
        }
    };
    let (width, height) = (320, 180);
    let mut page = stages::stage("page").expect("needs no model").shot;
    page.scene.ensure_lights_ready().expect("a lamp");
    // As the page is seen in `stages.rs`: 12 mm wide, and sharp only where the first page lies.
    let camera = |f_stop| {
        ThinLensCamera::new(
            Vec3::new(0.06, 0.42, 0.42),
            Vec3::new(0.02, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            31.6,
            36.0,
            f_stop,
            0.56,
        )
    };
    let mut scene = job_scene(page, camera(2.63));
    let mut session = RenderSession::new();
    let mut render = |scene: &mut PreparedRtScene, spp, denoiser_mode| {
        let job = RtJobParams {
            width,
            height,
            spp,
            max_bounces: 4,
            backend: RenderBackend::Cpu,
            rt_backend: RayTracingBackend::Auto,
            denoiser_mode,
            output_aovs: true,
            ..RtJobParams::default()
        };
        session.render(scene, &job).expect("a picture")
    };
    let screen = |picture: &[[f32; 4]]| -> Vec<[f32; 3]> {
        let one = |v: f32| (v / (1.0 + v)).clamp(0.0, 1.0);
        picture
            .iter()
            .map(|p| [one(p[0]), one(p[1]), one(p[2])])
            .collect()
    };
    for (f_stop, clean) in [(2.63, false), (0.0, true)] {
        scene.camera = camera(f_stop);
        let lens: RtCamera = scene.camera.to_rt_camera(16.0 / 9.0);
        assert_eq!(lens.aperture_radius == 0.0, clean);
        let out = render(&mut scene, 1, DenoiserMode::OidnCpu);
        let noisy = out.noisy_hdr_rgba32f.expect("as it was before");
        let (albedo, normal) = (
            out.albedo_aov.expect("albedo"),
            out.normal_aov.expect("normals"),
        );
        let input = DenoiseInput {
            width,
            height,
            beauty_rgba32f: noisy.as_flattened(),
            albedo: Some(AovBuffer::rgba32f(albedo.as_flattened())),
            normal: Some(AovBuffer::rgba32f(normal.as_flattened())),
            temporal_variance: None,
            prev_denoised_rgba32f: None,
        };
        let [told, not] = [clean, !clean].map(|clean| {
            let mut out = cleaner
                .denoise_with_aux(&input, clean)
                .expect("cleans")
                .rgba32f;
            let pixels = out.as_chunks_mut::<4>().0;
            pixels.iter_mut().zip(&noisy).for_each(|(p, n)| p[3] = n[3]);
            pixels.to_vec()
        });
        assert!(out.hdr_rgba32f == told && told != not, "f/{f_stop}");
        if !clean {
            let truth = screen(&render(&mut scene, 256, DenoiserMode::None).hdr_rgba32f);
            let off =
                |p: &[[f32; 4]]| judge::mean(&judge::flip(&truth, &screen(p), width as usize));
            let (told, not) = (off(&told), off(&not));
            println!("page of text through a lens: {told:.4} from the truth, {not:.4} if not told");
            assert!(told < 0.9 * not, "{told} against {not}");
        }
    }
}

/// Our own net on the processor and on the graphics card: both must come much closer to the truth than the
/// picture with noise and than the filter that was there before.
#[test]
fn our_own_net_cleans_film_jobs() {
    let mut room = film::room();
    room.scene.ensure_lights_ready().expect("lamps");
    let seen = room.camera;
    let (from, to) = (seen.origin, film::add(seen.origin, seen.forward));
    let vec = |v: film::V| Vec3::new(f64::from(v[0]), f64::from(v[1]), f64::from(v[2]));
    let camera = ThinLensCamera::new(
        vec(from),
        vec(to),
        Vec3::new(0.0, 1.0, 0.0),
        // As wide as the room is seen in `film`.
        36.0 * 9.0 / 16.0 / 2.0 / (0.5 * f64::from(seen.fov_y_rad)).tan(),
        36.0,
        0.0,
        1.0,
    );
    let mut scene = job_scene(room, camera);
    let mut session = RenderSession::new();
    let (width, height) = (320, 180);
    let mut render = |backend, spp, denoiser_mode| {
        let job = RtJobParams {
            width,
            height,
            spp,
            max_bounces: 5,
            backend,
            rt_backend: RayTracingBackend::Auto,
            denoiser_mode,
            ..RtJobParams::default()
        };
        session.render(&mut scene, &job)
    };
    let screen = |picture: &[[f32; 4]]| -> Vec<[f32; 3]> {
        let one = |v: f32| (v / (1.0 + v)).clamp(0.0, 1.0);
        picture
            .iter()
            .map(|p| [one(p[0]), one(p[1]), one(p[2])])
            .collect()
    };
    let truth = render(RenderBackend::Cpu, 384, DenoiserMode::None).expect("the truth");
    let truth = screen(&truth.hdr_rgba32f);
    let off = |p: &[[f32; 4]]| judge::mean(&judge::flip(&truth, &screen(p), width as usize));
    for backend in [RenderBackend::Cpu, RenderBackend::Gpu] {
        for spp in [1, 4] {
            let own = match render(backend, spp, DenoiserMode::Own) {
                Ok(own) => own,
                Err(e) if backend == RenderBackend::Gpu => {
                    eprintln!("without a graphics card: {e}");
                    return;
                }
                Err(e) => panic!("{e}"),
            };
            assert_eq!(own.denoiser_used, "own");
            let filter = render(backend, spp, DenoiserMode::ATrous).expect("a picture");
            let noisy = off(own.noisy_hdr_rgba32f.as_deref().expect("as it was before"));
            let [ours, before] = [&own, &filter].map(|out| off(&out.hdr_rgba32f));
            println!(
                "{backend:?}, {spp} samples: {ours:.4} from the truth, {noisy:.4} with noise, \
                 {before:.4} by the filter ({})",
                own.denoiser_reason
            );
            assert!(ours < 0.75 * noisy && ours < 0.9 * before);
        }
    }
}
