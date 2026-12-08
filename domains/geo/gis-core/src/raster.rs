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

impl DemGrid {
    pub fn from_ascii_grid(text: &str) -> Result<Self, String> {
        let mut ncols: Option<usize> = None;
        let mut nrows: Option<usize> = None;
        let mut xll: Option<f64> = None;
        let mut yll: Option<f64> = None;
        let mut cellsize: Option<f64> = None;
        let mut nodata: f64 = -9999.0;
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
            match key.as_str() {
                "ncols" => {
                    let v = parts
                        .next()
                        .ok_or_else(|| format!("missing ncols at line {}", line_idx + 1))?;
                    ncols = Some(v.parse().map_err(|_| format!("invalid ncols '{v}'"))?);
                }
                "nrows" => {
                    let v = parts
                        .next()
                        .ok_or_else(|| format!("missing nrows at line {}", line_idx + 1))?;
                    nrows = Some(v.parse().map_err(|_| format!("invalid nrows '{v}'"))?);
                }
                "xllcorner" | "xllcenter" => {
                    x_is_center = key == "xllcenter";
                    let v = parts
                        .next()
                        .ok_or_else(|| format!("missing {key} at line {}", line_idx + 1))?;
                    xll = Some(v.parse().map_err(|_| format!("invalid {key} '{v}'"))?);
                }
                "yllcorner" | "yllcenter" => {
                    y_is_center = key == "yllcenter";
                    let v = parts
                        .next()
                        .ok_or_else(|| format!("missing {key} at line {}", line_idx + 1))?;
                    yll = Some(v.parse().map_err(|_| format!("invalid {key} '{v}'"))?);
                }
                "cellsize" => {
                    let v = parts
                        .next()
                        .ok_or_else(|| format!("missing cellsize at line {}", line_idx + 1))?;
                    cellsize = Some(v.parse().map_err(|_| format!("invalid cellsize '{v}'"))?);
                }
                "nodata_value" => {
                    let v = parts
                        .next()
                        .ok_or_else(|| format!("missing nodata at line {}", line_idx + 1))?;
                    nodata = v.parse().map_err(|_| format!("invalid nodata '{v}'"))?;
                }
                _ => {
                    let first_val: f64 = first
                        .parse()
                        .map_err(|_| format!("unexpected header/data token '{first}'"))?;
                    values.push(first_val);
                    for tok in parts {
                        let val: f64 = tok
                            .parse()
                            .map_err(|_| format!("invalid grid value '{tok}'"))?;
                        values.push(val);
                    }
                }
            }
        }

        let ncols = ncols.ok_or("missing ncols header")?;
        let nrows = nrows.ok_or("missing nrows header")?;
        let cellsize = cellsize.ok_or("missing cellsize header")?;
        if cellsize <= 0.0 {
            return Err("cellsize must be positive".to_string());
        }
        let mut xllcorner = xll.ok_or("missing xllcorner/xllcenter header")?;
        let mut yllcorner = yll.ok_or("missing yllcorner/yllcenter header")?;
        if x_is_center {
            xllcorner -= 0.5 * cellsize;
        }
        if y_is_center {
            yllcorner -= 0.5 * cellsize;
        }

        let expected = ncols * nrows;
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
        let v = self.data[row * self.ncols + col];
        if (v - self.nodata).abs() < 1e-9 || v.is_nan() {
            None
        } else {
            Some(v)
        }
    }

    /// Bilinear elevation interpolation at world `(x, y)` where cell centers sit at
    /// `x = xllcorner + (col + 0.5) * cellsize`, `y = yllcorner + (nrows - 1 - row + 0.5) * cellsize`.
    pub fn sample_bilinear(&self, x: f64, y: f64) -> Option<f64> {
        if self.ncols == 0 || self.nrows == 0 {
            return None;
        }
        let fx = (x - self.xllcorner) / self.cellsize - 0.5;
        let top_y = self.yllcorner + (self.nrows as f64 - 0.5) * self.cellsize;
        let fy = (top_y - y) / self.cellsize;

        if fx < -0.5 || fx > (self.ncols as f64 - 0.5) || fy < -0.5 || fy > (self.nrows as f64 - 0.5) {
            return None;
        }

        let c0 = fx.floor().clamp(0.0, (self.ncols.saturating_sub(1)) as f64) as usize;
        let r0 = fy.floor().clamp(0.0, (self.nrows.saturating_sub(1)) as f64) as usize;
        let c1 = (c0 + 1).min(self.ncols - 1);
        let r1 = (r0 + 1).min(self.nrows - 1);

        let tx = (fx - c0 as f64).clamp(0.0, 1.0);
        let ty = (fy - r0 as f64).clamp(0.0, 1.0);

        let z00 = self.elev_at(c0, r0)?;
        let z10 = self.elev_at(c1, r0)?;
        let z01 = self.elev_at(c0, r1)?;
        let z11 = self.elev_at(c1, r1)?;

        let top = z00 * (1.0 - tx) + z10 * tx;
        let bot = z01 * (1.0 - tx) + z11 * tx;
        Some(top * (1.0 - ty) + bot * ty)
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
        let slope = (dz_dx * dz_dx + dz_dy * dz_dy).sqrt().atan();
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
                out.push_str(&format!("{val:.4}"));
            }
            out.push('\n');
        }
        out
    }
}
