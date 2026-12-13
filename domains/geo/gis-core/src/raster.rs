//! ESRI ASCII Grid DEM loader with bilinear elevation and slope/aspect gradient queries.

#[derive(Debug, Clone, PartialEq)]
pub struct DemGrid {
    pub ncols: usize,
    pub nrows: usize,
    pub xllcorner: f64,
    pub yllcorner: f64,
    pub cellsize: f64,
    pub nodata: f64,
    /// Row-major top-to-bottom (`row = 0` is northernmost edge).
    pub data: Vec<f64>,
}

fn set_header<T: std::str::FromStr>(
    slot: &mut Option<T>,
    key: &str,
    mut parts: std::str::SplitWhitespace<'_>,
    data_started: bool,
) -> Result<(), String> {
    if slot.is_some() || data_started {
        return Err(format!("duplicate or misplaced {key} header"));
    }
    let value = parts.next().ok_or_else(|| format!("missing {key} value"))?;
    if parts.next().is_some() {
        return Err(format!("multiple values for {key}"));
    }
    *slot = Some(
        value
            .parse()
            .map_err(|_| format!("invalid {key} '{value}'"))?,
    );
    Ok(())
}

impl DemGrid {
    pub fn from_ascii_grid(text: &str) -> Result<Self, String> {
        let mut ncols: Option<usize> = None;
        let mut nrows: Option<usize> = None;
        let mut xll: Option<f64> = None;
        let mut yll: Option<f64> = None;
        let mut cellsize: Option<f64> = None;
        let mut nodata: Option<f64> = None;
        let mut x_is_center = false;
        let mut y_is_center = false;
        let mut values = Vec::new();

        for (line_idx, raw_line) in text.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(first) = parts.next() else {
                continue;
            };
            let key = first.to_ascii_lowercase();
            let data_started = !values.is_empty();
            match key.as_str() {
                "ncols" => set_header(&mut ncols, &key, parts, data_started)?,
                "nrows" => set_header(&mut nrows, &key, parts, data_started)?,
                "xllcorner" | "xllcenter" => {
                    x_is_center = key == "xllcenter";
                    set_header(&mut xll, &key, parts, data_started)?;
                }
                "yllcorner" | "yllcenter" => {
                    y_is_center = key == "yllcenter";
                    set_header(&mut yll, &key, parts, data_started)?;
                }
                "cellsize" => set_header(&mut cellsize, &key, parts, data_started)?,
                "nodata_value" => set_header(&mut nodata, &key, parts, data_started)?,
                _ => {
                    for tok in std::iter::once(first).chain(parts) {
                        let value: f64 = tok
                            .parse()
                            .map_err(|_| format!("invalid grid value '{tok}'"))?;
                        if !value.is_finite() {
                            return Err(format!("nonfinite grid value at line {}", line_idx + 1));
                        }
                        values.push(value);
                    }
                }
            }
        }

        let ncols = ncols.ok_or("missing ncols header")?;
        let nrows = nrows.ok_or("missing nrows header")?;
        let cellsize = cellsize.ok_or("missing cellsize header")?;
        let nodata = nodata.unwrap_or(-9999.0);
        if !nodata.is_finite() {
            return Err("nonfinite nodata".into());
        }
        if x_is_center != y_is_center {
            return Err("DEM origin must use two centers or two corners".into());
        }
        if !cellsize.is_finite() || cellsize <= 0.0 {
            return Err("cellsize must be positive".to_string());
        }
        let mut xllcorner = xll.ok_or("missing xllcorner/xllcenter header")?;
        let mut yllcorner = yll.ok_or("missing yllcorner/yllcenter header")?;
        if x_is_center {
            xllcorner -= 0.5 * cellsize;
            yllcorner -= 0.5 * cellsize;
        }

        let expected = ncols.checked_mul(nrows).ok_or("DEM dimensions overflow")?;
        if expected == 0
            || !xllcorner.is_finite()
            || !yllcorner.is_finite()
            || xllcorner + cellsize == xllcorner
            || yllcorner + cellsize == yllcorner
            || !(xllcorner + ncols as f64 * cellsize).is_finite()
            || !(yllcorner + nrows as f64 * cellsize).is_finite()
        {
            return Err("invalid DEM extent".into());
        }
        if values.len() != expected {
            return Err(format!(
                "DEM expected {expected} cells ({ncols}x{nrows}), found {}",
                values.len()
            ));
        }

        Ok(Self {
            ncols,
            nrows,
            xllcorner,
            yllcorner,
            cellsize,
            nodata,
            data: values,
        })
    }

    pub fn elev_at(&self, col: usize, row: usize) -> Option<f64> {
        if col >= self.ncols || row >= self.nrows {
            return None;
        }
        let v = *self
            .data
            .get(row.checked_mul(self.ncols)?.checked_add(col)?)?;
        if v == self.nodata || !v.is_finite() {
            None
        } else {
            Some(v)
        }
    }

    /// Bilinear elevation interpolation at world `(x, y)` where cell centers sit at
    /// `x = xllcorner + (col + 0.5) * cellsize`, `y = yllcorner + (nrows - 1 - row + 0.5) * cellsize`.
    pub fn sample_bilinear(&self, x: f64, y: f64) -> Option<f64> {
        if self.ncols == 0 || self.nrows == 0 || !self.cellsize.is_finite() || self.cellsize <= 0.0
        {
            return None;
        }
        let index = |coord: f64, origin: f64, count: usize| {
            if !coord.is_finite()
                || !(origin..=origin + count as f64 * self.cellsize).contains(&coord)
            {
                return None;
            }
            let fraction = (coord - origin) / self.cellsize - 0.5;
            // Decimal cell sizes can lose precision when subtracting a large origin.
            // Snap only an exact world-space center, never a nearby missing sample.
            let nearest = fraction.round();
            Some(if coord == origin + (nearest + 0.5) * self.cellsize {
                nearest
            } else {
                fraction
            })
        };
        let fx = index(x, self.xllcorner, self.ncols)?;
        let fy = (self.nrows - 1) as f64 - index(y, self.yllcorner, self.nrows)?;

        let c0 = fx.floor().clamp(0.0, (self.ncols.saturating_sub(1)) as f64) as usize;
        let r0 = fy.floor().clamp(0.0, (self.nrows.saturating_sub(1)) as f64) as usize;
        let tx = (fx - c0 as f64).clamp(0.0, 1.0);
        let ty = (fy - r0 as f64).clamp(0.0, 1.0);

        // A missing cell invalidates the result only if its weight is nonzero.
        let c1 = if tx == 0.0 {
            c0
        } else {
            (c0 + 1).min(self.ncols - 1)
        };
        let r1 = if ty == 0.0 {
            r0
        } else {
            (r0 + 1).min(self.nrows - 1)
        };
        let z00 = self.elev_at(c0, r0)?;
        let z10 = self.elev_at(c1, r0)?;
        let z01 = self.elev_at(c0, r1)?;
        let z11 = self.elev_at(c1, r1)?;

        let top = z00 * (1.0 - tx) + z10 * tx;
        let bot = z01 * (1.0 - tx) + z11 * tx;
        let z = top * (1.0 - ty) + bot * ty;
        z.is_finite().then_some(z)
    }

    /// Finite-difference `(slope_rad, aspect_rad)` around `(x, y)` using `0.25 * cellsize` steps.
    pub fn slope_aspect_rad(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let h = 0.25 * self.cellsize;
        let zx1 = self.sample_bilinear(x + h, y)?;
        let zx0 = self.sample_bilinear(x - h, y)?;
        let zy1 = self.sample_bilinear(x, y + h)?;
        let zy0 = self.sample_bilinear(x, y - h)?;
        let dz_dx = (zx1 - zx0) / (2.0 * h);
        let dz_dy = (zy1 - zy0) / (2.0 * h);
        if !dz_dx.is_finite() || !dz_dy.is_finite() {
            return None;
        }
        let slope = dz_dx.hypot(dz_dy).atan();
        let aspect = (-dz_dx).atan2(-dz_dy).rem_euclid(std::f64::consts::TAU);
        Some((slope, aspect))
    }

    /// Exports the DEM grid in ESRI ASCII Grid (`.asc`) text format.
    pub fn to_ascii_grid(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "ncols {}\nnrows {}\nxllcorner {}\nyllcorner {}\ncellsize {}\nNODATA_value {}\n",
            self.ncols, self.nrows, self.xllcorner, self.yllcorner, self.cellsize, self.nodata
        ));
        for row in 0..self.nrows {
            for col in 0..self.ncols {
                if col > 0 {
                    out.push(' ');
                }
                let val = self.data[row * self.ncols + col];
                out.push_str(&val.to_string());
            }
            out.push('\n');
        }
        out
    }
}
