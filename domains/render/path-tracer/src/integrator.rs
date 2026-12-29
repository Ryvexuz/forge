//! Candidate BVH+NEE+MIS CPU path integrator and independent brute-force reference oracle.

use crate::bvh::{Hit, Triangle, intersect_bruteforce};
use crate::math::{Ray, Rng, RngExt, Vec3, Vec3Ext, seed_for_pixel};
use crate::sampling::{
    eval_and_pdf_bsdf_world, eval_bsdf_world, pdf_bsdf_world, power_heuristic, sample_bsdf,
};
use crate::scene::{AreaLight, Camera, Scene};
use threads::prelude::*;

#[derive(Debug, Clone)]
pub struct RenderOutput {
    pub width: u32,
    pub height: u32,
    pub radiance: Vec<Vec3>,
    pub albedo: Vec<Vec3>,
    pub normal: Vec<Vec3>,
}

#[derive(Debug, Clone, Copy)]
pub struct RenderParams {
    pub width: u32,
    pub height: u32,
    pub spp: u32,
    pub max_depth: u32,
    pub seed: u64,
    pub allow_indirect: bool,
}

#[derive(Clone, Copy)]
struct CameraBasis {
    eye: Vec3,
    forward: Vec3,
    right: Vec3,
    up: Vec3,
    half_w: f64,
    half_h: f64,
    w: f64,
    h: f64,
}

impl CameraBasis {
    fn new(cam: &Camera, w: u32, h: u32) -> Self {
        let forward = (cam.look_at - cam.eye)
            .normalize_checked()
            .unwrap_or(Vec3::new(0.0, 0.0, -1.0));
        let right = forward
            .cross(cam.up)
            .normalize_checked()
            .unwrap_or(Vec3::new(1.0, 0.0, 0.0));
        let up = right.cross(forward);
        let aspect = f64::from(w) / f64::from(h);
        let half_h = (cam.fov_y_deg.to_radians() * 0.5).tan();
        let half_w = aspect * half_h;
        Self {
            eye: cam.eye,
            forward,
            right,
            up,
            half_w,
            half_h,
            w: f64::from(w),
            h: f64::from(h),
        }
    }

    #[inline(always)]
    fn ray(&self, x: u32, y: u32, jx: f64, jy: f64) -> Ray {
        let ndc_x = ((f64::from(x) + jx) / self.w) * 2.0 - 1.0;
        let ndc_y = 1.0 - ((f64::from(y) + jy) / self.h) * 2.0;
        let dir = (self.forward + self.right * (ndc_x * self.half_w) + self.up * (ndc_y * self.half_h))
            .normalize_checked()
            .unwrap_or(self.forward);
        Ray {
            origin: self.eye,
            dir,
            t_min: 1e-5,
            t_max: 1e9,
        }
    }
}

#[derive(Clone, Copy)]
struct PreparedLight {
    tri_indices: [usize; 2],
    p0: f64,
    l_geom: Vec3,
    total_area: f64,
    emission: Vec3,
}

fn prepare_lights(scene: &Scene) -> Vec<PreparedLight> {
    let tris = scene.bvh.triangles();
    scene
        .lights
        .iter()
        .map(|light| {
            let tri0 = &tris[light.tri_indices[0]];
            let a0 = tri0.area();
            let p0 = a0 / light.total_area.max(1e-12);
            let l_geom = (tri0.v[1] - tri0.v[0])
                .cross(tri0.v[2] - tri0.v[0])
                .normalize_checked()
                .unwrap_or(Vec3::ZERO);
            PreparedLight {
                tri_indices: light.tri_indices,
                p0,
                l_geom,
                total_area: light.total_area,
                emission: light.emission,
            }
        })
        .collect()
}

fn generate_camera_ray(cam: &Camera, x: u32, y: u32, w: u32, h: u32, jx: f64, jy: f64) -> Ray {
    CameraBasis::new(cam, w, h).ray(x, y, jx, jy)
}

fn sample_light_point(tris: &[Triangle], light: &AreaLight, u_tri: f64, u1: f64, u2: f64) -> (Vec3, Vec3, usize) {
    let a0 = tris[light.tri_indices[0]].area();
    let p0 = a0 / light.total_area.max(1e-12);
    let tri_idx = if u_tri < p0 {
        light.tri_indices[0]
    } else {
        light.tri_indices[1]
    };
    let tri = &tris[tri_idx];
    let su = u1.sqrt();
    let b0 = 1.0 - su;
    let b1 = su * (1.0 - u2);
    let b2 = su * u2;
    let pos = tri.v[0] * b0 + tri.v[1] * b1 + tri.v[2] * b2;
    let gn = (tri.v[1] - tri.v[0])
        .cross(tri.v[2] - tri.v[0])
        .normalize_checked()
        .unwrap_or(Vec3::new(0.0, -1.0, 0.0));
    (pos, gn, tri_idx)
}

#[inline]
fn sample_prepared_light_pos(tris: &[Triangle], light: &PreparedLight, u_tri: f64, u1: f64, u2: f64) -> Vec3 {
    let tri_idx = if u_tri < light.p0 {
        light.tri_indices[0]
    } else {
        light.tri_indices[1]
    };
    let tri = &tris[tri_idx];
    let su = u1.sqrt();
    let b0 = 1.0 - su;
    let b1 = su * (1.0 - u2);
    let b2 = su * u2;
    tri.v[0] * b0 + tri.v[1] * b1 + tri.v[2] * b2
}

fn trace_path_candidate(
    scene: &Scene,
    lights: &[PreparedLight],
    sun_wi: Option<(Vec3, Vec3)>,
    mut ray: Ray,
    rng: &mut Rng,
    max_depth: u32,
    allow_indirect: bool,
) -> (Vec3, Vec3, Vec3) {
    let mut accum = Vec3::ZERO;
    let mut throughput = Vec3::ONE;
    let mut primary_albedo = Vec3::ZERO;
    let mut primary_normal = Vec3::ZERO;
    let mut prev_bsdf_pdf = 0.0_f64;
    let tris = scene.bvh.triangles();

    for depth in 0..max_depth {
        let Some(hit) = scene.bvh.intersect(&ray) else {
            accum += throughput.hadamard(scene.env_radiance);
            break;
        };
        let mat = &scene.materials[hit.material_id as usize];
        if depth == 0 {
            primary_albedo = mat.base_color;
            primary_normal = hit.shading_normal;
        }
        let wo = -ray.dir;

        // Emission contribution (MIS weighted when hit via BSDF bounce from depth > 0).
        if mat.emission.max_component() > 0.0 {
            if depth == 0 || lights.is_empty() {
                accum += throughput.hadamard(mat.emission);
            } else {
                let mut light_area = 0.0;
                for l in lights {
                    if l.tri_indices[0] == hit.tri_idx || l.tri_indices[1] == hit.tri_idx {
                        light_area = l.total_area;
                        break;
                    }
                }
                if light_area > 0.0 {
                    let dist2 = (hit.pos - ray.origin).length_sq();
                    let cos_l = hit.geom_normal.dot(wo).abs().max(1e-9);
                    let pdf_light = dist2 / (cos_l * light_area);
                    let w_mis = power_heuristic(prev_bsdf_pdf, pdf_light / (lights.len() as f64));
                    accum += throughput.hadamard(mat.emission) * w_mis;
                } else {
                    accum += throughput.hadamard(mat.emission);
                }
            }
            break;
        }

        // Next Event Estimation (direct illumination on area emitters with MIS)
        if !lights.is_empty() {
            let n_lights = lights.len();
            let l_idx = (rng.next_u64() as usize) % n_lights;
            let light = &lights[l_idx];
            let l_pos = sample_prepared_light_pos(
                tris,
                light,
                rng.next_f64(),
                rng.next_f64(),
                rng.next_f64(),
            );
            let to_light = l_pos - hit.pos;
            let dist = to_light.length();
            if dist > 1e-6 {
                let wi = to_light / dist;
                let cos_surf = hit.shading_normal.dot(wi);
                let cos_light = light.l_geom.dot(-wi).abs();
                if cos_surf > 0.0 && cos_light > 1e-9 {
                    let shadow_ray = Ray {
                        origin: hit.pos + hit.geom_normal * 1e-5,
                        dir: wi,
                        t_min: 1e-5,
                        t_max: dist - 2e-5,
                    };
                    if !scene.bvh.any_hit(&shadow_ray) {
                        let pdf_light = (dist * dist) / (cos_light * light.total_area * (n_lights as f64));
                        let (f, pdf_bsdf) = eval_and_pdf_bsdf_world(mat, hit.shading_normal, wo, wi);
                        let w_mis = power_heuristic(pdf_light, pdf_bsdf);
                        let contrib = throughput
                            .hadamard(f)
                            .hadamard(light.emission)
                            * (cos_surf * w_mis / pdf_light);
                        if contrib.is_finite() {
                            accum += contrib;
                        }
                    }
                }
            }
        }

        // Next Event Estimation on optional directional sun light
        if let Some((wi, sun_rad)) = sun_wi {
            let cos_surf = hit.shading_normal.dot(wi);
            if cos_surf > 0.0 {
                let shadow_ray = Ray {
                    origin: hit.pos + hit.geom_normal * 1e-5,
                    dir: wi,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                if !scene.bvh.any_hit(&shadow_ray) {
                    let f = eval_bsdf_world(mat, hit.shading_normal, wo, wi);
                    let contrib = throughput.hadamard(f).hadamard(sun_rad) * cos_surf;
                    if contrib.is_finite() {
                        accum += contrib;
                    }
                }
            }
        }

        // Indirect / sky continuation
        if !allow_indirect && (!lights.is_empty() || scene.sun.is_some()) {
            break;
        }
        let Some(sample) = sample_bsdf(mat, hit.shading_normal, wo, rng.next_f64(), rng.next_f64(), rng.next_f64()) else {
            break;
        };
        throughput = throughput.hadamard(sample.weight);
        prev_bsdf_pdf = sample.pdf;
        if !throughput.is_finite() || throughput.max_component() <= 0.0 {
            break;
        }
        if depth >= 3 {
            let p_survive = throughput.max_component().clamp(0.05, 0.95);
            if rng.next_f64() > p_survive {
                break;
            }
            throughput /= p_survive;
        }
        let offset_n = if hit.geom_normal.dot(sample.wi_world) >= 0.0 {
            hit.geom_normal
        } else {
            -hit.geom_normal
        };
        ray = Ray {
            origin: hit.pos + offset_n * 1e-5,
            dir: sample.wi_world,
            t_min: 1e-5,
            t_max: 1e9,
        };
    }

    (accum, primary_albedo, primary_normal)
}

/// Candidate CPU path tracer render (BVH + NEE + MIS + AOVs).
#[must_use]
pub fn render_candidate(scene: &Scene, params: RenderParams) -> RenderOutput {
    let w = params.width as usize;
    let h = params.height as usize;
    let total = w * h;
    let mut radiance = vec![Vec3::ZERO; total];
    let mut albedo = vec![Vec3::ZERO; total];
    let mut normal = vec![Vec3::ZERO; total];
    if w == 0 || h == 0 {
        return RenderOutput {
            width: params.width,
            height: params.height,
            radiance,
            albedo,
            normal,
        };
    }
    let inv_spp = 1.0 / f64::from(params.spp.max(1));
    let cam = CameraBasis::new(&scene.camera, params.width, params.height);
    let lights = prepare_lights(scene);
    let sun_wi = scene
        .sun
        .and_then(|s| s.to_light.normalize_checked().map(|wi| (wi, s.radiance)));

    threads::Pool::shared().run(|| {
        radiance
            .par_chunks_mut(w)
            .zip(albedo.par_chunks_mut(w))
            .zip(normal.par_chunks_mut(w))
            .enumerate()
            .for_each(|(y_usize, ((rad_row, alb_row), nrm_row))| {
                let y = y_usize as u32;
                for x_usize in 0..w {
                    let x = x_usize as u32;
                    let mut sum_rad = Vec3::ZERO;
                    let mut sum_alb = Vec3::ZERO;
                    let mut sum_nrm = Vec3::ZERO;
                    for s in 0..params.spp {
                        let mut rng = Rng::from_seed(seed_for_pixel(params.seed, x, y, s));
                        let jx = rng.next_f64();
                        let jy = rng.next_f64();
                        let ray = cam.ray(x, y, jx, jy);
                        let (r, a, n) = trace_path_candidate(
                            scene,
                            &lights,
                            sun_wi,
                            ray,
                            &mut rng,
                            params.max_depth,
                            params.allow_indirect,
                        );
                        sum_rad += r;
                        sum_alb += a;
                        sum_nrm += n;
                    }
                    rad_row[x_usize] = sum_rad * inv_spp;
                    alb_row[x_usize] = sum_alb * inv_spp;
                    nrm_row[x_usize] = sum_nrm.normalize_checked().unwrap_or(Vec3::ZERO);
                }
            });
    });

    RenderOutput {
        width: params.width,
        height: params.height,
        radiance,
        albedo,
        normal,
    }
}

/// Independent brute-force recursive reference oracle (linear primitive scan, stratified 2D cells, no BVH/MIS/RR).
#[must_use]
pub fn render_independent_bruteforce_reference(scene: &Scene, params: RenderParams) -> Vec<Vec3> {
    let tris = scene.bvh.triangles();
    let total = (params.width as usize) * (params.height as usize);
    let mut out = vec![Vec3::ZERO; total];
    let inv_spp = 1.0 / f64::from(params.spp.max(1));
    let grid = (f64::from(params.spp).sqrt().floor() as u32).max(1);

    fn trace_rec(
        scene: &Scene,
        tris: &[Triangle],
        ray: Ray,
        rng: &mut Rng,
        depth: u32,
        max_depth: u32,
        strata_u: (f64, f64),
    ) -> Vec3 {
        if depth >= max_depth {
            return Vec3::ZERO;
        }
        let Some(hit): Option<Hit> = intersect_bruteforce(tris, &ray) else {
            return scene.env_radiance;
        };
        let mat = &scene.materials[hit.material_id as usize];
        if mat.emission.max_component() > 0.0 {
            return mat.emission;
        }
        let wo = -ray.dir;
        let mut rad = Vec3::ZERO;
        if !scene.lights.is_empty() {
            let light = &scene.lights[0];
            let (lu1, lu2) = if depth == 0 {
                strata_u
            } else {
                (rng.next_f64(), rng.next_f64())
            };
            let (l_pos, l_norm, _) = sample_light_point(tris, light, rng.next_f64(), lu1, lu2);
            let dvec = l_pos - hit.pos;
            let dist = dvec.length();
            if dist > 1e-6 {
                let wi = dvec / dist;
                let cos_s = hit.shading_normal.dot(wi);
                let cos_l = l_norm.dot(-wi).abs();
                if cos_s > 0.0 && cos_l > 1e-9 {
                    let sray = Ray {
                        origin: hit.pos + hit.geom_normal * 1e-5,
                        dir: wi,
                        t_min: 1e-5,
                        t_max: dist - 2e-5,
                    };
                    if intersect_bruteforce(tris, &sray).is_none() {
                        let f = eval_bsdf_world(mat, hit.shading_normal, wo, wi);
                        let pdf_light = (dist * dist) / (cos_l * light.total_area);
                        let pdf_bsdf = pdf_bsdf_world(mat, hit.shading_normal, wo, wi);
                        // Balance heuristic (distinct from candidate's power heuristic).
                        let w_bal = pdf_light / (pdf_light + pdf_bsdf).max(1e-30);
                        rad += f.hadamard(light.emission) * (cos_s * w_bal / pdf_light);
                    }
                }
            }
        }
        if let Some(sun) = scene.sun
            && let Some(wi) = sun.to_light.normalize_checked()
        {
            let cos_s = hit.shading_normal.dot(wi);
            if cos_s > 0.0 {
                let sray = Ray {
                    origin: hit.pos + hit.geom_normal * 1e-5,
                    dir: wi,
                    t_min: 1e-5,
                    t_max: 1e9,
                };
                if intersect_bruteforce(tris, &sray).is_none() {
                    let f = eval_bsdf_world(mat, hit.shading_normal, wo, wi);
                    rad += f.hadamard(sun.radiance) * cos_s;
                }
            }
        }
        if let Some(sample) = sample_bsdf(
            mat,
            hit.shading_normal,
            wo,
            rng.next_f64(),
            rng.next_f64(),
            rng.next_f64(),
        ) {
            let offset_n = if hit.geom_normal.dot(sample.wi_world) >= 0.0 {
                hit.geom_normal
            } else {
                -hit.geom_normal
            };
            let next_ray = Ray {
                origin: hit.pos + offset_n * 1e-5,
                dir: sample.wi_world,
                t_min: 1e-5,
                t_max: 1e9,
            };
            if let Some(nh) = intersect_bruteforce(tris, &next_ray) {
                let nmat = &scene.materials[nh.material_id as usize];
                if nmat.emission.max_component() > 0.0 {
                    if !scene.lights.is_empty() {
                        let light = &scene.lights[0];
                        let dist2 = (nh.pos - next_ray.origin).length_sq();
                        let cos_l = nh.geom_normal.dot(-sample.wi_world).abs().max(1e-9);
                        let pdf_light = dist2 / (cos_l * light.total_area);
                        let w_bal = sample.pdf / (sample.pdf + pdf_light).max(1e-30);
                        rad += sample.weight.hadamard(nmat.emission) * w_bal;
                    } else {
                        rad += sample.weight.hadamard(nmat.emission);
                    }
                } else {
                    let indir = trace_rec(scene, tris, next_ray, rng, depth + 1, max_depth, strata_u);
                    rad += sample.weight.hadamard(indir);
                }
            } else {
                rad += sample.weight.hadamard(scene.env_radiance);
            }
        }
        rad
    }

    for y in 0..params.height {
        for x in 0..params.width {
            let idx = (y as usize) * (params.width as usize) + (x as usize);
            let mut sum = Vec3::ZERO;
            for s in 0..params.spp {
                let mut rng = Rng::from_seed(seed_for_pixel(params.seed ^ 0xA5A5_5A5A_1234_5678, x, y, s));
                let sx = (s % grid) as f64;
                let sy = ((s / grid) % grid) as f64;
                let inv_g = 1.0 / f64::from(grid);
                let jx = (sx + rng.next_f64()) * inv_g;
                let jy = (sy + rng.next_f64()) * inv_g;
                // Distinct uncorrelated shuffle for stratified light coordinates
                let ls = ((s.wrapping_mul(29).wrapping_add(13)) % params.spp.max(1)) as f64;
                let lu1 = (((ls as u32 % grid) as f64) + rng.next_f64()) * inv_g;
                let lu2 = ((((ls as u32 / grid) % grid) as f64) + rng.next_f64()) * inv_g;
                let ray = generate_camera_ray(&scene.camera, x, y, params.width, params.height, jx, jy);
                sum += trace_rec(scene, tris, ray, &mut rng, 0, params.max_depth, (lu1, lu2));
            }
            out[idx] = sum * inv_spp;
        }
    }
    out
}

/// Computes `(rel_rmse, mse, abs_rmse, ref_rms)` across all image pixels and RGB channels.
#[must_use]
pub fn image_error_metrics(candidate: &[Vec3], reference: &[Vec3]) -> (f64, f64, f64, f64) {
    assert_eq!(candidate.len(), reference.len());
    let n = (candidate.len() * 3) as f64;
    let mut sq_err = 0.0;
    let mut sq_ref = 0.0;
    for (c, r) in candidate.iter().zip(reference) {
        let d = *c - *r;
        sq_err += d.dot(d);
        sq_ref += r.dot(*r);
    }
    let mse = sq_err / n;
    let abs_rmse = mse.sqrt();
    let ref_rms = (sq_ref / n).sqrt();
    let rel_rmse = if ref_rms > 1e-12 { abs_rmse / ref_rms } else { abs_rmse };
    (rel_rmse, mse, abs_rmse, ref_rms)
}
