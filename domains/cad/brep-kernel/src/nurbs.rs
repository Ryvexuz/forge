use crate::config::{BrepConfig, validate_physical_f64};
use crate::error::CadError;
use crate::math::{
    Vec3, check_finite_f64, check_vec3_bounded, cross3, normalize3, scale3, sub3,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurveSample {
    pub point: Vec3,
    pub d1: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceSample {
    pub point: Vec3,
    pub du: Vec3,
    pub dv: Vec3,
    pub normal: Vec3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NurbsCurve {
    pub degree: usize,
    pub knots: Vec<f64>,
    pub poles: Vec<Vec3>,
    pub weights: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NurbsSurface {
    pub degree_u: usize,
    pub degree_v: usize,
    pub knots_u: Vec<f64>,
    pub knots_v: Vec<f64>,
    pub poles: Vec<Vec<Vec3>>,
    pub weights: Vec<Vec<f64>>,
}

impl NurbsCurve {
    pub fn new(
        degree: usize,
        knots: Vec<f64>,
        poles: Vec<Vec3>,
        weights: Vec<f64>,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        let curve = Self {
            degree,
            knots,
            poles,
            weights,
        };
        curve.validate(config)?;
        Ok(curve)
    }

    pub fn validate(&self, config: &BrepConfig) -> Result<(), CadError> {
        if self.degree == 0 || self.degree > config.max_nurbs_degree {
            return Err(CadError::out_of_band(
                "nurbs_curve.degree",
                format!(
                    "degree={} outside [1, {}]",
                    self.degree, config.max_nurbs_degree
                ),
            ));
        }
        let n_poles = self.poles.len();
        if n_poles < self.degree + 1 {
            return Err(CadError::invalid_input(
                "nurbs_curve.poles",
                format!("poles len {n_poles} < degree + 1 ({})", self.degree + 1),
            ));
        }
        if n_poles > config.max_nurbs_poles {
            return Err(CadError::resource_limit(format!(
                "nurbs_curve poles {n_poles} exceeds max_nurbs_poles={}",
                config.max_nurbs_poles
            )));
        }
        if self.weights.len() != n_poles {
            return Err(CadError::invalid_input(
                "nurbs_curve.weights",
                format!("weights len {} != poles len {n_poles}", self.weights.len()),
            ));
        }
        let expected_knots = n_poles + self.degree + 1;
        if self.knots.len() != expected_knots {
            return Err(CadError::invalid_input(
                "nurbs_curve.knots",
                format!(
                    "knots len {} != expected {expected_knots}",
                    self.knots.len()
                ),
            ));
        }
        validate_knot_vector(&self.knots, self.degree, n_poles, "nurbs_curve.knots")?;
        for (i, &p) in self.poles.iter().enumerate() {
            let _ = check_vec3_bounded(p, config.coord_abs_max_mm, &format!("curve.pole[{i}]"))?;
        }
        for (i, &w) in self.weights.iter().enumerate() {
            validate_physical_f64(
                &format!("curve.weight[{i}]"),
                w,
                config.weight_min,
                config.weight_max,
            )?;
        }
        Ok(())
    }

    pub fn domain(&self) -> (f64, f64) {
        let t_min = self.knots[self.degree];
        let t_max = self.knots[self.poles.len()];
        (t_min, t_max)
    }

    pub fn evaluate(&self, t: f64) -> Result<Vec3, CadError> {
        let _ = self.validate_param(t)?;
        let n = self.poles.len() - 1;
        let span = find_span(n, self.degree, t, &self.knots);
        let p = self.degree;
        let mut stack = [0.0_f64; MAX_STACK_BASIS];
        let heap;
        let basis: &[f64] = if p < MAX_STACK_BASIS {
            basis_funs_into(span, t, p, &self.knots, &mut stack[..=p]);
            &stack[..=p]
        } else {
            heap = basis_funs(span, t, p, &self.knots);
            &heap
        };

        let mut num = [0.0; 3];
        let mut w_sum = 0.0;
        let base = span - p;
        for (j, &b_val) in basis.iter().enumerate() {
            let idx = base + j;
            let bw = b_val * self.weights[idx];
            let pt = self.poles[idx];
            num[0] += bw * pt[0];
            num[1] += bw * pt[1];
            num[2] += bw * pt[2];
            w_sum += bw;
        }
        if !w_sum.is_finite() || w_sum.abs() <= 1e-15 {
            return Err(CadError::invalid_input(
                "nurbs_curve.evaluate",
                "zero homogeneous weight sum",
            ));
        }
        Ok([num[0] / w_sum, num[1] / w_sum, num[2] / w_sum])
    }

    pub fn derivatives(&self, t: f64) -> Result<CurveSample, CadError> {
        let _ = self.validate_param(t)?;
        let n = self.poles.len() - 1;
        let span = find_span(n, self.degree, t, &self.knots);
        let p = self.degree;
        let mut s0 = [0.0_f64; MAX_STACK_BASIS];
        let mut s1 = [0.0_f64; MAX_STACK_BASIS];
        let heap;
        let (d0, d1): (&[f64], &[f64]) = if p < MAX_STACK_BASIS {
            basis_funs_and_d1_into(span, t, p, &self.knots, &mut s0[..=p], &mut s1[..=p]);
            (&s0[..=p], &s1[..=p])
        } else {
            heap = basis_funs_and_ders(span, t, p, 1, &self.knots);
            (&heap[0], &heap[1])
        };

        let mut a0 = [0.0; 3];
        let mut a1 = [0.0; 3];
        let mut w0 = 0.0;
        let mut w1 = 0.0;
        let base = span - p;
        for j in 0..=p {
            let idx = base + j;
            let w = self.weights[idx];
            let pt = self.poles[idx];
            let b0 = d0[j] * w;
            let b1 = d1[j] * w;
            a0[0] += b0 * pt[0];
            a0[1] += b0 * pt[1];
            a0[2] += b0 * pt[2];
            a1[0] += b1 * pt[0];
            a1[1] += b1 * pt[1];
            a1[2] += b1 * pt[2];
            w0 += b0;
            w1 += b1;
        }
        if !w0.is_finite() || w0.abs() <= 1e-15 {
            return Err(CadError::invalid_input(
                "nurbs_curve.derivatives",
                "zero homogeneous weight sum",
            ));
        }
        let point = [a0[0] / w0, a0[1] / w0, a0[2] / w0];
        let d1 = scale3(sub3(a1, scale3(point, w1)), 1.0 / w0);
        Ok(CurveSample { point, d1 })
    }

    fn validate_param(&self, t: f64) -> Result<f64, CadError> {
        let t = check_finite_f64(t, "nurbs_curve.t")?;
        if t != 0.0 && t.abs() < f64::MIN_POSITIVE {
            return Err(CadError::out_of_band(
                "nurbs_curve.t",
                format!("subnormal parameter {t}"),
            ));
        }
        let (t_min, t_max) = self.domain();
        if t < t_min || t > t_max {
            return Err(CadError::out_of_band(
                "nurbs_curve.t",
                format!("parameter {t} outside domain [{t_min}, {t_max}]"),
            ));
        }
        Ok(t)
    }
}

impl NurbsSurface {
    pub fn new(
        degree_u: usize,
        degree_v: usize,
        knots_u: Vec<f64>,
        knots_v: Vec<f64>,
        poles: Vec<Vec<Vec3>>,
        weights: Vec<Vec<f64>>,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        let surf = Self {
            degree_u,
            degree_v,
            knots_u,
            knots_v,
            poles,
            weights,
        };
        surf.validate(config)?;
        Ok(surf)
    }

    pub fn validate(&self, config: &BrepConfig) -> Result<(), CadError> {
        if self.degree_u == 0 || self.degree_u > config.max_nurbs_degree {
            return Err(CadError::out_of_band(
                "nurbs_surface.degree_u",
                format!(
                    "degree_u={} outside [1, {}]",
                    self.degree_u, config.max_nurbs_degree
                ),
            ));
        }
        if self.degree_v == 0 || self.degree_v > config.max_nurbs_degree {
            return Err(CadError::out_of_band(
                "nurbs_surface.degree_v",
                format!(
                    "degree_v={} outside [1, {}]",
                    self.degree_v, config.max_nurbs_degree
                ),
            ));
        }

        let nu = self.poles.len();
        if nu < self.degree_u + 1 {
            return Err(CadError::invalid_input(
                "nurbs_surface.poles",
                format!("nu={nu} < degree_u + 1 ({})", self.degree_u + 1),
            ));
        }
        if nu > config.max_nurbs_poles {
            return Err(CadError::resource_limit(format!(
                "nu={nu} exceeds max_nurbs_poles={}",
                config.max_nurbs_poles
            )));
        }
        let nv = self.poles[0].len();
        if nv < self.degree_v + 1 {
            return Err(CadError::invalid_input(
                "nurbs_surface.poles",
                format!("nv={nv} < degree_v + 1 ({})", self.degree_v + 1),
            ));
        }
        if nv > config.max_nurbs_poles {
            return Err(CadError::resource_limit(format!(
                "nv={nv} exceeds max_nurbs_poles={}",
                config.max_nurbs_poles
            )));
        }

        if self.weights.len() != nu {
            return Err(CadError::invalid_input(
                "nurbs_surface.weights",
                format!("weights rows {} != nu={nu}", self.weights.len()),
            ));
        }
        for i in 0..nu {
            if self.poles[i].len() != nv {
                return Err(CadError::invalid_input(
                    "nurbs_surface.poles",
                    format!("poles row {i} len {} != nv={nv}", self.poles[i].len()),
                ));
            }
            if self.weights[i].len() != nv {
                return Err(CadError::invalid_input(
                    "nurbs_surface.weights",
                    format!("weights row {i} len {} != nv={nv}", self.weights[i].len()),
                ));
            }
        }

        let exp_ku = nu + self.degree_u + 1;
        if self.knots_u.len() != exp_ku {
            return Err(CadError::invalid_input(
                "nurbs_surface.knots_u",
                format!("knots_u len {} != expected {exp_ku}", self.knots_u.len()),
            ));
        }
        let exp_kv = nv + self.degree_v + 1;
        if self.knots_v.len() != exp_kv {
            return Err(CadError::invalid_input(
                "nurbs_surface.knots_v",
                format!("knots_v len {} != expected {exp_kv}", self.knots_v.len()),
            ));
        }

        validate_knot_vector(&self.knots_u, self.degree_u, nu, "nurbs_surface.knots_u")?;
        validate_knot_vector(&self.knots_v, self.degree_v, nv, "nurbs_surface.knots_v")?;

        for i in 0..nu {
            for j in 0..nv {
                let _ = check_vec3_bounded(
                    self.poles[i][j],
                    config.coord_abs_max_mm,
                    &format!("surface.pole[{i}][{j}]"),
                )?;
                validate_physical_f64(
                    &format!("surface.weight[{i}][{j}]"),
                    self.weights[i][j],
                    config.weight_min,
                    config.weight_max,
                )?;
            }
        }
        Ok(())
    }

    pub fn domain(&self) -> ((f64, f64), (f64, f64)) {
        let u_min = self.knots_u[self.degree_u];
        let u_max = self.knots_u[self.poles.len()];
        let v_min = self.knots_v[self.degree_v];
        let v_max = self.knots_v[self.poles[0].len()];
        ((u_min, u_max), (v_min, v_max))
    }

    pub fn evaluate(&self, u: f64, v: f64) -> Result<Vec3, CadError> {
        let (u, v) = self.validate_params(u, v)?;
        let nu_idx = self.poles.len() - 1;
        let nv_idx = self.poles[0].len() - 1;
        let pu = self.degree_u;
        let pv = self.degree_v;
        let span_u = find_span(nu_idx, pu, u, &self.knots_u);
        let span_v = find_span(nv_idx, pv, v, &self.knots_v);
        let mut su = [0.0_f64; MAX_STACK_BASIS];
        let mut sv = [0.0_f64; MAX_STACK_BASIS];
        let (hu, hv);
        let bu: &[f64] = if pu < MAX_STACK_BASIS {
            basis_funs_into(span_u, u, pu, &self.knots_u, &mut su[..=pu]);
            &su[..=pu]
        } else {
            hu = basis_funs(span_u, u, pu, &self.knots_u);
            &hu
        };
        let bv: &[f64] = if pv < MAX_STACK_BASIS {
            basis_funs_into(span_v, v, pv, &self.knots_v, &mut sv[..=pv]);
            &sv[..=pv]
        } else {
            hv = basis_funs(span_v, v, pv, &self.knots_v);
            &hv
        };

        let mut num = [0.0; 3];
        let mut w_sum = 0.0;
        let base_u = span_u - pu;
        let base_v = span_v - pv;
        for (iu, &nu_val) in bu.iter().enumerate() {
            let i = base_u + iu;
            let row_p = &self.poles[i][base_v..=span_v];
            let row_w = &self.weights[i][base_v..=span_v];
            let mut row_num = [0.0; 3];
            let mut row_w_sum = 0.0;
            for jv in 0..=pv {
                let bw = bv[jv] * row_w[jv];
                let p = row_p[jv];
                row_num[0] += bw * p[0];
                row_num[1] += bw * p[1];
                row_num[2] += bw * p[2];
                row_w_sum += bw;
            }
            num[0] += nu_val * row_num[0];
            num[1] += nu_val * row_num[1];
            num[2] += nu_val * row_num[2];
            w_sum += nu_val * row_w_sum;
        }
        if !w_sum.is_finite() || w_sum.abs() <= 1e-15 {
            return Err(CadError::invalid_input(
                "nurbs_surface.evaluate",
                "zero homogeneous weight sum",
            ));
        }
        Ok([num[0] / w_sum, num[1] / w_sum, num[2] / w_sum])
    }

    /// Evaluates surface point, partial derivatives `du`, `dv`, and unit normal `normalize(du x dv)`.
    pub fn derivatives(&self, u: f64, v: f64) -> Result<SurfaceSample, CadError> {
        let (a00, a10, a01, w00, w10, w01) = self.homogeneous_partials(u, v)?;
        let point = [a00[0] / w00, a00[1] / w00, a00[2] / w00];
        let du = scale3(sub3(a10, scale3(point, w10)), 1.0 / w00);
        let dv = scale3(sub3(a01, scale3(point, w01)), 1.0 / w00);
        let normal = normalize3(cross3(du, dv), "nurbs_surface.normal")?;
        Ok(SurfaceSample {
            point,
            du,
            dv,
            normal,
        })
    }

    /// Evaluates point and unnormalized cross product `du x dv` without failing on degenerate poles.
    pub(crate) fn point_and_cross(&self, u: f64, v: f64) -> Result<(Vec3, Vec3), CadError> {
        let (a00, a10, a01, w00, w10, w01) = self.homogeneous_partials(u, v)?;
        let point = [a00[0] / w00, a00[1] / w00, a00[2] / w00];
        let du = scale3(sub3(a10, scale3(point, w10)), 1.0 / w00);
        let dv = scale3(sub3(a01, scale3(point, w01)), 1.0 / w00);
        Ok((point, cross3(du, dv)))
    }

    /// Evaluates a 16x16 Gauss-Legendre tensor-product span for divergence integration,
    /// precomputing the 16 U and 16 V basis/derivative vectors once per span.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn integrate_gl16_span(
        &self,
        u_nodes: &[f64; 16],
        u_weights: &[f64; 16],
        v_nodes: &[f64; 16],
        v_weights: &[f64; 16],
        sense: f64,
    ) -> Result<(f64, f64, [f64; 3]), CadError> {
        let pu = self.degree_u;
        let pv = self.degree_v;
        if pu >= MAX_STACK_BASIS || pv >= MAX_STACK_BASIS {
            let mut area = 0.0;
            let mut vol_3x = 0.0;
            let mut moment_2x = [0.0; 3];
            for iu in 0..16 {
                for iv in 0..16 {
                    let w = u_weights[iu] * v_weights[iv];
                    let (pt, raw_cross) = self.point_and_cross(u_nodes[iu], v_nodes[iv])?;
                    let c = scale3(raw_cross, sense);
                    area += w * crate::math::norm3(c);
                    vol_3x += w * crate::math::dot3(pt, c);
                    for k in 0..3 {
                        moment_2x[k] += w * pt[k] * pt[k] * c[k];
                    }
                }
            }
            return Ok((area, vol_3x, moment_2x));
        }

        let nu_idx = self.poles.len() - 1;
        let nv_idx = self.poles[0].len() - 1;

        let mut v_spans = [0_usize; 16];
        let mut dv0_all = [[0.0_f64; MAX_STACK_BASIS]; 16];
        let mut dv1_all = [[0.0_f64; MAX_STACK_BASIS]; 16];
        for iv in 0..16 {
            let v = v_nodes[iv];
            let _ = self.validate_params(u_nodes[0], v)?;
            let sv = find_span(nv_idx, pv, v, &self.knots_v);
            v_spans[iv] = sv;
            basis_funs_and_d1_into(
                sv,
                v,
                pv,
                &self.knots_v,
                &mut dv0_all[iv][..=pv],
                &mut dv1_all[iv][..=pv],
            );
        }

        let mut area = 0.0;
        let mut vol_3x = 0.0;
        let mut moment_2x = [0.0; 3];
        let mut du0 = [0.0_f64; MAX_STACK_BASIS];
        let mut du1 = [0.0_f64; MAX_STACK_BASIS];

        for iu in 0..16 {
            let u = u_nodes[iu];
            let _ = self.validate_params(u, v_nodes[0])?;
            let span_u = find_span(nu_idx, pu, u, &self.knots_u);
            basis_funs_and_d1_into(span_u, u, pu, &self.knots_u, &mut du0[..=pu], &mut du1[..=pu]);
            let base_u = span_u - pu;
            let wu = u_weights[iu];

            for iv in 0..16 {
                let span_v = v_spans[iv];
                let base_v = span_v - pv;
                let dv0 = &dv0_all[iv][..=pv];
                let dv1 = &dv1_all[iv][..=pv];

                let mut a00 = [0.0; 3];
                let mut a10 = [0.0; 3];
                let mut a01 = [0.0; 3];
                let mut w00 = 0.0;
                let mut w10 = 0.0;
                let mut w01 = 0.0;

                for iu_b in 0..=pu {
                    let i = base_u + iu_b;
                    let nu0 = du0[iu_b];
                    let nu1 = du1[iu_b];
                    let row_p = &self.poles[i][base_v..=span_v];
                    let row_w = &self.weights[i][base_v..=span_v];
                    let mut row_a0 = [0.0; 3];
                    let mut row_a1 = [0.0; 3];
                    let mut row_w0 = 0.0;
                    let mut row_w1 = 0.0;
                    for jv in 0..=pv {
                        let w = row_w[jv];
                        let p = row_p[jv];
                        let nv0 = dv0[jv] * w;
                        let nv1 = dv1[jv] * w;
                        row_a0[0] += nv0 * p[0];
                        row_a0[1] += nv0 * p[1];
                        row_a0[2] += nv0 * p[2];
                        row_w0 += nv0;
                        row_a1[0] += nv1 * p[0];
                        row_a1[1] += nv1 * p[1];
                        row_a1[2] += nv1 * p[2];
                        row_w1 += nv1;
                    }
                    a00[0] += nu0 * row_a0[0];
                    a00[1] += nu0 * row_a0[1];
                    a00[2] += nu0 * row_a0[2];
                    w00 += nu0 * row_w0;
                    a10[0] += nu1 * row_a0[0];
                    a10[1] += nu1 * row_a0[1];
                    a10[2] += nu1 * row_a0[2];
                    w10 += nu1 * row_w0;
                    a01[0] += nu0 * row_a1[0];
                    a01[1] += nu0 * row_a1[1];
                    a01[2] += nu0 * row_a1[2];
                    w01 += nu0 * row_w1;
                }

                if !w00.is_finite() || w00.abs() <= 1e-15 {
                    return Err(CadError::invalid_input(
                        "nurbs_surface.derivatives",
                        "zero homogeneous weight sum",
                    ));
                }
                let pt = [a00[0] / w00, a00[1] / w00, a00[2] / w00];
                let du = scale3(sub3(a10, scale3(pt, w10)), 1.0 / w00);
                let dv = scale3(sub3(a01, scale3(pt, w01)), 1.0 / w00);
                let c = scale3(cross3(du, dv), sense);
                let w = wu * v_weights[iv];
                area += w * crate::math::norm3(c);
                vol_3x += w * crate::math::dot3(pt, c);
                for k in 0..3 {
                    moment_2x[k] += w * pt[k] * pt[k] * c[k];
                }
            }
        }
        Ok((area, vol_3x, moment_2x))
    }

    fn homogeneous_partials(
        &self,
        u: f64,
        v: f64,
    ) -> Result<(Vec3, Vec3, Vec3, f64, f64, f64), CadError> {
        let (u, v) = self.validate_params(u, v)?;
        let nu_idx = self.poles.len() - 1;
        let nv_idx = self.poles[0].len() - 1;
        let pu = self.degree_u;
        let pv = self.degree_v;
        let span_u = find_span(nu_idx, pu, u, &self.knots_u);
        let span_v = find_span(nv_idx, pv, v, &self.knots_v);

        let mut su0 = [0.0_f64; MAX_STACK_BASIS];
        let mut su1 = [0.0_f64; MAX_STACK_BASIS];
        let mut sv0 = [0.0_f64; MAX_STACK_BASIS];
        let mut sv1 = [0.0_f64; MAX_STACK_BASIS];
        let (hu, hv);
        let (du0, du1): (&[f64], &[f64]) = if pu < MAX_STACK_BASIS {
            basis_funs_and_d1_into(span_u, u, pu, &self.knots_u, &mut su0[..=pu], &mut su1[..=pu]);
            (&su0[..=pu], &su1[..=pu])
        } else {
            hu = basis_funs_and_ders(span_u, u, pu, 1, &self.knots_u);
            (&hu[0], &hu[1])
        };
        let (dv0, dv1): (&[f64], &[f64]) = if pv < MAX_STACK_BASIS {
            basis_funs_and_d1_into(span_v, v, pv, &self.knots_v, &mut sv0[..=pv], &mut sv1[..=pv]);
            (&sv0[..=pv], &sv1[..=pv])
        } else {
            hv = basis_funs_and_ders(span_v, v, pv, 1, &self.knots_v);
            (&hv[0], &hv[1])
        };

        let mut a00 = [0.0; 3];
        let mut a10 = [0.0; 3];
        let mut a01 = [0.0; 3];
        let mut w00 = 0.0;
        let mut w10 = 0.0;
        let mut w01 = 0.0;
        let base_u = span_u - pu;
        let base_v = span_v - pv;

        for iu in 0..=pu {
            let i = base_u + iu;
            let nu0 = du0[iu];
            let nu1 = du1[iu];
            let row_p = &self.poles[i][base_v..=span_v];
            let row_w = &self.weights[i][base_v..=span_v];
            let mut row_a0 = [0.0; 3];
            let mut row_a1 = [0.0; 3];
            let mut row_w0 = 0.0;
            let mut row_w1 = 0.0;

            for jv in 0..=pv {
                let w = row_w[jv];
                let p = row_p[jv];
                let nv0 = dv0[jv] * w;
                let nv1 = dv1[jv] * w;
                row_a0[0] += nv0 * p[0];
                row_a0[1] += nv0 * p[1];
                row_a0[2] += nv0 * p[2];
                row_w0 += nv0;

                row_a1[0] += nv1 * p[0];
                row_a1[1] += nv1 * p[1];
                row_a1[2] += nv1 * p[2];
                row_w1 += nv1;
            }

            a00[0] += nu0 * row_a0[0];
            a00[1] += nu0 * row_a0[1];
            a00[2] += nu0 * row_a0[2];
            w00 += nu0 * row_w0;

            a10[0] += nu1 * row_a0[0];
            a10[1] += nu1 * row_a0[1];
            a10[2] += nu1 * row_a0[2];
            w10 += nu1 * row_w0;

            a01[0] += nu0 * row_a1[0];
            a01[1] += nu0 * row_a1[1];
            a01[2] += nu0 * row_a1[2];
            w01 += nu0 * row_w1;
        }

        if !w00.is_finite() || w00.abs() <= 1e-15 {
            return Err(CadError::invalid_input(
                "nurbs_surface.derivatives",
                "zero homogeneous weight sum",
            ));
        }
        Ok((a00, a10, a01, w00, w10, w01))
    }

    fn validate_params(&self, u: f64, v: f64) -> Result<(f64, f64), CadError> {
        let u = check_finite_f64(u, "nurbs_surface.u")?;
        let v = check_finite_f64(v, "nurbs_surface.v")?;
        if u != 0.0 && u.abs() < f64::MIN_POSITIVE {
            return Err(CadError::out_of_band(
                "nurbs_surface.u",
                format!("subnormal parameter {u}"),
            ));
        }
        if v != 0.0 && v.abs() < f64::MIN_POSITIVE {
            return Err(CadError::out_of_band(
                "nurbs_surface.v",
                format!("subnormal parameter {v}"),
            ));
        }
        let ((u_min, u_max), (v_min, v_max)) = self.domain();
        if u < u_min || u > u_max {
            return Err(CadError::out_of_band(
                "nurbs_surface.u",
                format!("u={u} outside domain [{u_min}, {u_max}]"),
            ));
        }
        if v < v_min || v > v_max {
            return Err(CadError::out_of_band(
                "nurbs_surface.v",
                format!("v={v} outside domain [{v_min}, {v_max}]"),
            ));
        }
        Ok((u, v))
    }

    /// Canonical rational Bezier quarter-cylinder patch of radius `radius` and height `height`
    /// over `x^2 + y^2 = radius^2, x >= 0, y >= 0, z in [0, height]`.
    pub fn quarter_cylinder_patch(
        radius: f64,
        height: f64,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        validate_physical_f64("radius", radius, config.radius_min_mm, config.radius_max_mm)?;
        validate_physical_f64("height", height, config.length_min_mm, config.length_max_mm)?;

        let w1 = std::f64::consts::FRAC_1_SQRT_2;
        let poles = vec![
            vec![[radius, 0.0, 0.0], [radius, 0.0, height]],
            vec![[radius, radius, 0.0], [radius, radius, height]],
            vec![[0.0, radius, 0.0], [0.0, radius, height]],
        ];
        let weights = vec![vec![1.0, 1.0], vec![w1, w1], vec![1.0, 1.0]];
        Self::new(
            2,
            1,
            vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            vec![0.0, 0.0, 1.0, 1.0],
            poles,
            weights,
            config,
        )
    }

    /// Exact knot-inserted quarter-cylinder patch split at `u = 0.5` with a repeated interior
    /// knot `[0, 0, 0, 0.5, 0.5, 1, 1, 1]`, geometrically identical to `quarter_cylinder_patch`.
    pub fn subdivided_quarter_cylinder_patch(
        radius: f64,
        height: f64,
        config: &BrepConfig,
    ) -> Result<Self, CadError> {
        validate_physical_f64("radius", radius, config.radius_min_mm, config.radius_max_mm)?;
        validate_physical_f64("height", height, config.length_min_mm, config.length_max_mm)?;

        let w1 = std::f64::consts::FRAC_1_SQRT_2;
        // Homogeneous poles for one z-slice: H0=(R,0,z,1), H1=(w1*R, w1*R, w1*z, w1), H2=(0,R,z,1)
        let split_slice = |z: f64| -> ([Vec3; 5], [f64; 5]) {
            let h0 = [radius, 0.0, z, 1.0];
            let h1 = [w1 * radius, w1 * radius, w1 * z, w1];
            let h2 = [0.0, radius, z, 1.0];
            let avg = |a: [f64; 4], b: [f64; 4]| -> [f64; 4] {
                [
                    0.5 * (a[0] + b[0]),
                    0.5 * (a[1] + b[1]),
                    0.5 * (a[2] + b[2]),
                    0.5 * (a[3] + b[3]),
                ]
            };
            let q0 = avg(h0, h1);
            let q1 = avg(h1, h2);
            let r0 = avg(q0, q1);
            let hs = [h0, q0, r0, q1, h2];
            let mut pts = [[0.0; 3]; 5];
            let mut ws = [0.0; 5];
            for k in 0..5 {
                let w = hs[k][3];
                pts[k] = [hs[k][0] / w, hs[k][1] / w, hs[k][2] / w];
                ws[k] = w;
            }
            (pts, ws)
        };

        let (p_bot, w_bot) = split_slice(0.0);
        let (p_top, w_top) = split_slice(height);
        let poles = (0..5).map(|i| vec![p_bot[i], p_top[i]]).collect();
        let weights = (0..5).map(|i| vec![w_bot[i], w_top[i]]).collect();

        Self::new(
            2,
            1,
            vec![0.0, 0.0, 0.0, 0.5, 0.5, 1.0, 1.0, 1.0],
            vec![0.0, 0.0, 1.0, 1.0],
            poles,
            weights,
            config,
        )
    }
}

pub(crate) fn unique_knot_spans(knots: &[f64], t_min: f64, t_max: f64) -> Vec<(f64, f64)> {
    let mut breaks = Vec::new();
    for &k in knots {
        if k >= t_min && k <= t_max {
            if let Some(&last) = breaks.last() {
                let diff: f64 = k - last;
                if diff.abs() > 1e-14 {
                    breaks.push(k);
                }
            } else {
                breaks.push(k);
            }
        }
    }
    if breaks.is_empty() {
        return vec![(t_min, t_max)];
    }
    let mut spans = Vec::new();
    for w in breaks.windows(2) {
        if w[1] > w[0] {
            spans.push((w[0], w[1]));
        }
    }
    if spans.is_empty() {
        spans.push((t_min, t_max));
    }
    spans
}

fn validate_knot_vector(
    knots: &[f64],
    degree: usize,
    n_poles: usize,
    context: &str,
) -> Result<(), CadError> {
    for (i, &k) in knots.iter().enumerate() {
        let kf = check_finite_f64(k, context)?;
        if kf != 0.0 && kf.abs() < f64::MIN_POSITIVE {
            return Err(CadError::out_of_band(
                context,
                format!("subnormal knot at index {i} ({kf})"),
            ));
        }
        if i > 0 && kf < knots[i - 1] {
            return Err(CadError::invalid_input(
                context,
                format!(
                    "knots must be non-decreasing: knots[{i}]={kf} < knots[{}]={}",
                    i - 1,
                    knots[i - 1]
                ),
            ));
        }
    }

    let t_min = knots[degree];
    let t_max = knots[n_poles];
    if t_min >= t_max {
        return Err(CadError::invalid_input(
            context,
            format!("empty parameter domain [{t_min}, {t_max}]"),
        ));
    }

    let mut i = 0usize;
    while i < knots.len() {
        let val = knots[i];
        let mut mult = 1usize;
        while i + mult < knots.len() && knots[i + mult] == val {
            mult += 1;
        }
        let is_interior = val > t_min && val < t_max;
        let max_mult = if is_interior { degree } else { degree + 1 };
        if mult > max_mult {
            return Err(CadError::invalid_input(
                context,
                format!(
                    "knot {val} has multiplicity {mult} exceeding allowed {max_mult}"
                ),
            ));
        }
        i += mult;
    }

    Ok(())
}

/// Piegl & Tiller Algorithm A2.1: finds knot span index `i` such that
/// `knots[i] <= u < knots[i + 1]` with `knots[i] < knots[i + 1]`,
/// or the rightmost non-zero span ending at `knots[n + 1]` when `u == knots[n + 1]`.
pub(crate) fn find_span(n: usize, p: usize, u: f64, knots: &[f64]) -> usize {
    if u >= knots[n + 1] {
        let mut span = n;
        while span > p && (knots[span] - knots[span + 1]).abs() == 0.0 {
            span -= 1;
        }
        return span;
    }
    if u <= knots[p] {
        let mut span = p;
        while span < n && (knots[span] - knots[span + 1]).abs() == 0.0 {
            span += 1;
        }
        return span;
    }
    let mut low = p;
    let mut high = n + 1;
    let mut mid = (low + high) / 2;
    while u < knots[mid] || u >= knots[mid + 1] {
        if u < knots[mid] {
            high = mid;
        } else {
            low = mid;
        }
        mid = (low + high) / 2;
    }
    mid
}

const MAX_STACK_BASIS: usize = 17;

/// Zero-allocation stack version of Piegl & Tiller Algorithm A2.2 (`p < MAX_STACK_BASIS`).
#[inline]
fn basis_funs_into(span: usize, u: f64, p: usize, knots: &[f64], n: &mut [f64]) {
    let mut left = [0.0_f64; MAX_STACK_BASIS];
    let mut right = [0.0_f64; MAX_STACK_BASIS];
    n[0] = 1.0;
    for j in 1..=p {
        left[j] = u - knots[span + 1 - j];
        right[j] = knots[span + j] - u;
        let mut saved = 0.0;
        for r in 0..j {
            let temp = n[r] / (right[r + 1] + left[j - r]);
            n[r] = saved + right[r + 1] * temp;
            saved = left[j - r] * temp;
        }
        n[j] = saved;
    }
}

/// Zero-allocation stack version of Piegl & Tiller Algorithm A2.3 for `n_der == 1`
/// (`p < MAX_STACK_BASIS`), matching `basis_funs_and_ders` bit-for-bit.
#[inline]
fn basis_funs_and_d1_into(
    span: usize,
    u: f64,
    p: usize,
    knots: &[f64],
    d0: &mut [f64],
    d1: &mut [f64],
) {
    let stride = p + 1;
    let mut ndu = [0.0_f64; MAX_STACK_BASIS * MAX_STACK_BASIS];
    let mut left = [0.0_f64; MAX_STACK_BASIS];
    let mut right = [0.0_f64; MAX_STACK_BASIS];

    ndu[0] = 1.0;
    for j in 1..=p {
        left[j] = u - knots[span + 1 - j];
        right[j] = knots[span + j] - u;
        let mut saved = 0.0;
        for r in 0..j {
            let denom = right[r + 1] + left[j - r];
            ndu[j * stride + r] = denom;
            let temp = ndu[r * stride + (j - 1)] / denom;
            ndu[r * stride + j] = saved + right[r + 1] * temp;
            saved = left[j - r] * temp;
        }
        ndu[j * stride + j] = saved;
    }

    for j in 0..=p {
        d0[j] = ndu[j * stride + p];
    }

    // k = 1 specialization of A2.3 with identical arithmetic order.
    let pk = p - 1;
    let pf = p as f64;
    for r in 0..=p {
        let mut d = 0.0;
        if r >= 1 {
            let rku = r - 1;
            let a0 = 1.0 / ndu[p * stride + rku];
            d = a0 * ndu[rku * stride + pk];
        }
        if r <= pk {
            let a1 = -1.0 / ndu[p * stride + r];
            d += a1 * ndu[r * stride + pk];
        }
        d1[r] = d * pf;
    }
}

/// Piegl & Tiller Algorithm A2.2: computes all non-vanishing B-spline basis functions `N[0..=p]`.
pub(crate) fn basis_funs(span: usize, u: f64, p: usize, knots: &[f64]) -> Vec<f64> {
    let mut n = vec![0.0; p + 1];
    let mut left = vec![0.0; p + 1];
    let mut right = vec![0.0; p + 1];
    n[0] = 1.0;
    for j in 1..=p {
        left[j] = u - knots[span + 1 - j];
        right[j] = knots[span + j] - u;
        let mut saved = 0.0;
        for r in 0..j {
            let temp = n[r] / (right[r + 1] + left[j - r]);
            n[r] = saved + right[r + 1] * temp;
            saved = left[j - r] * temp;
        }
        n[j] = saved;
    }
    n
}

/// Piegl & Tiller Algorithm A2.3: computes non-zero basis functions and derivatives up to `n_der`.
pub(crate) fn basis_funs_and_ders(
    span: usize,
    u: f64,
    p: usize,
    n_der: usize,
    knots: &[f64],
) -> Vec<Vec<f64>> {
    let mut ndu = vec![vec![0.0; p + 1]; p + 1];
    let mut left = vec![0.0; p + 1];
    let mut right = vec![0.0; p + 1];

    ndu[0][0] = 1.0;
    for j in 1..=p {
        left[j] = u - knots[span + 1 - j];
        right[j] = knots[span + j] - u;
        let mut saved = 0.0;
        for r in 0..j {
            ndu[j][r] = right[r + 1] + left[j - r];
            let temp = ndu[r][j - 1] / ndu[j][r];
            ndu[r][j] = saved + right[r + 1] * temp;
            saved = left[j - r] * temp;
        }
        ndu[j][j] = saved;
    }

    let mut ders = vec![vec![0.0; p + 1]; n_der + 1];
    for j in 0..=p {
        ders[0][j] = ndu[j][p];
    }

    let mut a = vec![vec![0.0; p + 1]; 2];
    for r in 0..=p {
        let mut s1 = 0usize;
        let mut s2 = 1usize;
        a[0][0] = 1.0;
        for k in 1..=n_der {
            let mut d = 0.0;
            let rk = r as isize - k as isize;
            let pk = p as isize - k as isize;
            if r >= k {
                let rku = rk as usize;
                a[s2][0] = a[s1][0] / ndu[(pk + 1) as usize][rku];
                d = a[s2][0] * ndu[rku][pk as usize];
            }
            let j1: usize = if rk >= -1 { 1 } else { (-rk) as usize };
            let j2: usize = if (r as isize - 1) <= pk {
                k - 1
            } else {
                p - r
            };
            for j in j1..=j2 {
                let idx = (rk + j as isize) as usize;
                a[s2][j] = (a[s1][j] - a[s1][j - 1]) / ndu[(pk + 1) as usize][idx];
                d += a[s2][j] * ndu[idx][pk as usize];
            }
            if (r as isize) <= pk {
                a[s2][k] = -a[s1][k - 1] / ndu[(pk + 1) as usize][r];
                d += a[s2][k] * ndu[r][pk as usize];
            }
            ders[k][r] = d;
            std::mem::swap(&mut s1, &mut s2);
        }
    }

    let mut r_fac = p as f64;
    for (k, der_row) in ders.iter_mut().enumerate().take(n_der + 1).skip(1) {
        for val in der_row.iter_mut().take(p + 1) {
            *val *= r_fac;
        }
        r_fac *= (p - k) as f64;
    }

    ders
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{dist3, dot3, norm3};
    use std::path::PathBuf;

    fn test_config() -> BrepConfig {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        BrepConfig::load_from_crate_dir(&crate_dir).unwrap()
    }

    #[test]
    fn quarter_cylinder_and_subdivided_patch_match_analytic_circle_and_derivatives() {
        let cfg = test_config();
        let r = 10.0;
        let h = 20.0;
        let s1 = NurbsSurface::quarter_cylinder_patch(r, h, &cfg).unwrap();
        let s2 = NurbsSurface::subdivided_quarter_cylinder_patch(r, h, &cfg).unwrap();

        let samples = [0.0, 0.1, 0.25, 0.5, 0.75, 0.9, 1.0];
        for &u in &samples {
            for &v in &[0.0, 0.35, 1.0] {
                let d1 = s1.derivatives(u, v).unwrap();
                let d2 = s2.derivatives(u, v).unwrap();

                let rad_xy = (d1.point[0] * d1.point[0] + d1.point[1] * d1.point[1]).sqrt();
                assert!((rad_xy - r).abs() < 1e-12, "rad_xy={rad_xy}");
                assert!((d1.point[2] - v * h).abs() < 1e-12);
                assert!(dist3(d1.point, d2.point) < 1e-12);
                assert!(dist3(d1.du, d2.du) < 1e-11);
                assert!(dist3(d1.dv, d2.dv) < 1e-12);
                assert!(dist3(d1.normal, d2.normal) < 1e-12);

                let expected_n = [d1.point[0] / r, d1.point[1] / r, 0.0];
                assert!(dist3(d1.normal, expected_n) < 1e-12);
                assert!((norm3(d1.normal) - 1.0).abs() < 1e-14);
                assert!(dot3(d1.du, d1.normal).abs() < 1e-12);
            }
        }

        // Central finite-difference verification of du, dv at interior sample
        let eps = 1e-6;
        let d_mid = s2.derivatives(0.5, 0.4).unwrap();
        let p_up = s2.evaluate(0.5 + eps, 0.4).unwrap();
        let p_um = s2.evaluate(0.5 - eps, 0.4).unwrap();
        let fd_u = scale3(sub3(p_up, p_um), 1.0 / (2.0 * eps));
        assert!(dist3(d_mid.du, fd_u) < 1e-7);
    }

    #[test]
    fn nurbs_validation_rejects_bad_knots_weights_and_out_of_domain() {
        let cfg = test_config();
        let patch = NurbsSurface::quarter_cylinder_patch(10.0, 20.0, &cfg).unwrap();
        assert!(matches!(
            patch.evaluate(-0.01, 0.5),
            Err(CadError::OutOfBand { .. })
        ));
        assert!(matches!(
            patch.derivatives(0.5, 1.01),
            Err(CadError::OutOfBand { .. })
        ));

        let mut bad_w = patch.clone();
        bad_w.weights[1][0] = 0.0;
        assert!(matches!(
            bad_w.validate(&cfg),
            Err(CadError::OutOfBand { .. })
        ));

        let mut bad_k = patch.clone();
        bad_k.knots_u = vec![0.0, 0.0, 0.0, 0.5, 0.5, 0.5, 1.0, 1.0];
        assert!(bad_k.validate(&cfg).is_err());
    }
}
