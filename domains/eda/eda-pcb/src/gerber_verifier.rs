//! Independent local RS-274X/X2 + Excellon rasterizing verifier.
//!
//! Parses raw Gerber and Excellon text completely from scratch without sharing
//! `PcbBoard` structs or the exporter's parser, rasterizes every fabrication
//! layer at configurable DPI, checks pad-to-mask alignment, drill-to-pad
//! concentricity, zero silk-over-pad overlap, and board-outline containment,
//! and exports composite RGBA / PPM inspection images.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use crate::error::EdaError;
use crate::fab::FabPackage;

const INCH_TO_MM: f64 = 25.4;

/// Raw Gerber/Excellon text inputs for independent visual verification.
#[derive(Debug, Clone, Copy)]
pub struct GerberLayerSet<'a> {
    pub top_copper: &'a str,
    pub bottom_copper: &'a str,
    pub top_mask: &'a str,
    pub bottom_mask: &'a str,
    pub top_silk: &'a str,
    pub bottom_silk: &'a str,
    pub top_paste: &'a str,
    pub bottom_paste: &'a str,
    pub board_outline: &'a str,
    pub pth_drill: &'a str,
    pub npth_drill: &'a str,
}

impl<'a> GerberLayerSet<'a> {
    /// Extracts only the raw Gerber/Excellon text files from a [`FabPackage`].
    pub fn from_fab_package(pkg: &'a FabPackage) -> Self {
        Self {
            top_copper: pkg.top_copper_gtl.as_str(),
            bottom_copper: pkg.bottom_copper_gbl.as_str(),
            top_mask: pkg.top_solder_mask_gts.as_str(),
            bottom_mask: pkg.bottom_solder_mask_gbs.as_str(),
            top_silk: pkg.top_silkscreen_gto.as_str(),
            bottom_silk: pkg.bottom_silkscreen_gbo.as_str(),
            top_paste: pkg.top_solder_paste_gtp.as_str(),
            bottom_paste: pkg.bottom_solder_paste_gbp.as_str(),
            board_outline: pkg.board_outline_gko.as_str(),
            pth_drill: pkg.pth_drill_excellon.as_str(),
            npth_drill: pkg.npth_drill_excellon.as_str(),
        }
    }
}

/// Configurable parameters for the independent Gerber/Excellon rasterizing verifier.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualVerifyOptions {
    /// Rasterization resolution in dots per inch (default: `254.0` DPI = `10 px/mm` = `0.10 mm/px`).
    pub dpi: f64,
    /// Extra border margin around the parsed board outline in millimeters (default: `1.0`).
    pub border_margin_mm: f64,
    /// Maximum allowed center offset between a copper pad and its solder-mask opening (mm).
    pub max_pad_mask_offset_mm: f64,
    /// Maximum allowed center offset between a PTH drill hit and its top/bottom copper pad (mm).
    pub max_drill_offset_mm: f64,
    /// Tolerance for checking whether features lie inside the parsed board outline (mm).
    pub outline_containment_tol_mm: f64,
    /// Resource cap on pixels (`width * height`) per layer bitmap.
    ///
    /// The verifier allocates 14 single-byte layer bitmaps (plus an optional 4-byte/pixel RGBA
    /// composite when [`VisualVerificationResult::render_composite`] is called, ~18 bytes/pixel
    /// total across all buffers). The default of `16_000_000` pixels per layer bounds peak memory
    /// to ~288 MB while comfortably covering boards up to 400 × 400 mm at 254 DPI (or 200 × 200 mm
    /// at 508 DPI).
    pub max_pixels: usize,
}

impl Default for VisualVerifyOptions {
    fn default() -> Self {
        Self {
            dpi: 254.0,
            border_margin_mm: 1.0,
            max_pad_mask_offset_mm: 0.05,
            max_drill_offset_mm: 0.05,
            outline_containment_tol_mm: 0.02,
            max_pixels: 16_000_000,
        }
    }
}

impl VisualVerifyOptions {
    fn validate(&self) -> Result<(), EdaError> {
        if !self.dpi.is_finite() || self.dpi <= 0.0 || self.dpi > 25_400.0 {
            return Err(EdaError::invalid_input(
                "VisualVerifyOptions::dpi",
                format!("dpi must be finite and in (0, 25400], got {}", self.dpi),
            ));
        }
        if !self.border_margin_mm.is_finite() || self.border_margin_mm < 0.0 {
            return Err(EdaError::invalid_input(
                "VisualVerifyOptions::border_margin_mm",
                format!(
                    "border_margin_mm must be >= 0, got {}",
                    self.border_margin_mm
                ),
            ));
        }
        if !self.max_pad_mask_offset_mm.is_finite() || self.max_pad_mask_offset_mm < 0.0 {
            return Err(EdaError::invalid_input(
                "VisualVerifyOptions::max_pad_mask_offset_mm",
                "max_pad_mask_offset_mm must be finite and >= 0",
            ));
        }
        if !self.max_drill_offset_mm.is_finite() || self.max_drill_offset_mm < 0.0 {
            return Err(EdaError::invalid_input(
                "VisualVerifyOptions::max_drill_offset_mm",
                "max_drill_offset_mm must be finite and >= 0",
            ));
        }
        if !self.outline_containment_tol_mm.is_finite() || self.outline_containment_tol_mm < 0.0 {
            return Err(EdaError::invalid_input(
                "VisualVerifyOptions::outline_containment_tol_mm",
                "outline_containment_tol_mm must be finite and >= 0",
            ));
        }
        if self.max_pixels == 0 {
            return Err(EdaError::invalid_input(
                "VisualVerifyOptions::max_pixels",
                "max_pixels must be > 0",
            ));
        }
        Ok(())
    }
}

/// Which PCB side to render in a composite inspection image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositeSide {
    Top,
    Bottom,
}

/// Defect category reported by the independent visual verifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisualDefectKind {
    OpenOrInvalidOutline,
    OutsideBoardOutline,
    MissingMaskOpening,
    MaskMisalignment,
    MaskUndersized,
    OrphanMaskOpening,
    DrillMisalignment,
    DrillBreakout,
    NpthCopperOverlap,
    SilkOverPad,
}

/// One visual / alignment defect detected directly from Gerber/Excellon text & bitmaps.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualDefect {
    pub kind: VisualDefectKind,
    pub layer: String,
    pub location_mm: [f64; 2],
    pub measured_mm: f64,
    pub detail: String,
}

/// Per-layer 1-bit-per-pixel raster bitmap (stored as `0` or `1` bytes, bottom-up in Gerber Y).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerBitmap {
    pub width: usize,
    pub height: usize,
    pub dpi_x100: u64,
    pub origin_mm: [i64; 2],
    pub pixels: Vec<u8>,
}

impl LayerBitmap {
    fn new(width: usize, height: usize, dpi: f64, origin_mm: [f64; 2]) -> Self {
        Self {
            width,
            height,
            dpi_x100: (dpi * 100.0).round() as u64,
            origin_mm: [
                (origin_mm[0] * 1_000_000.0).round() as i64,
                (origin_mm[1] * 1_000_000.0).round() as i64,
            ],
            pixels: vec![0u8; width * height],
        }
    }

    pub fn lit_pixels(&self) -> usize {
        self.pixels.iter().filter(|&&p| p != 0).count()
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> u8 {
        self.pixels[y * self.width + x]
    }

    #[inline]
    fn set(&mut self, x: usize, y: usize, val: u8) {
        self.pixels[y * self.width + x] = val;
    }

    /// Counts pixels where both `self` and `other` are non-zero.
    pub fn overlap_pixels(&self, other: &Self) -> usize {
        self.pixels
            .iter()
            .zip(other.pixels.iter())
            .filter(|&(&a, &b)| a != 0 && b != 0)
            .count()
    }
}

/// All rasterized per-layer bitmaps produced by the independent verifier.
#[derive(Debug, Clone)]
pub struct RasterizedLayers {
    pub top_copper: LayerBitmap,
    pub bottom_copper: LayerBitmap,
    pub top_pads: LayerBitmap,
    pub bottom_pads: LayerBitmap,
    pub top_mask: LayerBitmap,
    pub bottom_mask: LayerBitmap,
    pub top_silk: LayerBitmap,
    pub bottom_silk: LayerBitmap,
    pub top_paste: LayerBitmap,
    pub bottom_paste: LayerBitmap,
    pub outline: LayerBitmap,
    pub outline_interior: LayerBitmap,
    pub pth_drills: LayerBitmap,
    pub npth_drills: LayerBitmap,
}

/// Composite RGBA inspection image (row-major top-down, 4 bytes per pixel `[R, G, B, A]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    pub fn pixel_at(&self, x: usize, y: usize) -> [u8; 4] {
        let base = (y * self.width + x) * 4;
        [
            self.pixels[base],
            self.pixels[base + 1],
            self.pixels[base + 2],
            self.pixels[base + 3],
        ]
    }

    /// Encodes the image as a binary PPM (`P6`) byte buffer.
    pub fn to_ppm_p6(&self) -> Vec<u8> {
        let mut header = String::new();
        let _ = writeln!(header, "P6\n{} {}\n255", self.width, self.height);
        let mut out = Vec::with_capacity(header.len() + self.width * self.height * 3);
        out.extend_from_slice(header.as_bytes());
        for rgba in self.pixels.as_chunks::<4>().0 {
            out.push(rgba[0]);
            out.push(rgba[1]);
            out.push(rgba[2]);
        }
        out
    }

    /// Writes the composite inspection image to disk as binary PPM (`P6`).
    pub fn write_ppm_p6(&self, path: &Path) -> Result<(), EdaError> {
        let bytes = self.to_ppm_p6();
        std::fs::write(path, bytes).map_err(|e| EdaError::io(path.display().to_string(), e))
    }
}

/// Summary report produced by independent visual verification of a fabrication package.
#[derive(Debug, Clone, PartialEq)]
pub struct VisualVerificationReport {
    pub passed: bool,
    pub dpi: f64,
    pub bitmap_width: usize,
    pub bitmap_height: usize,
    pub board_min_mm: [f64; 2],
    pub board_max_mm: [f64; 2],
    pub board_width_mm: f64,
    pub board_height_mm: f64,
    pub top_pads_checked: usize,
    pub top_pads_aligned: usize,
    pub bottom_pads_checked: usize,
    pub bottom_pads_aligned: usize,
    pub pad_mask_alignment_ratio: f64,
    pub max_pad_mask_offset_mm: f64,
    pub pth_drills_checked: usize,
    pub pth_drills_aligned: usize,
    pub npth_drills_checked: usize,
    pub drill_alignment_ratio: f64,
    pub max_drill_offset_mm: f64,
    pub top_silk_over_pad_pixels: usize,
    pub bottom_silk_over_pad_pixels: usize,
    pub total_silk_over_pad_pixels: usize,
    pub outside_outline_pixels: usize,
    pub top_copper_regions: usize,
    pub bottom_copper_regions: usize,
    pub defects: Vec<VisualDefect>,
}

/// Full output of [`verify_gerber_layers`] / [`verify_fab_package_visually`], containing
/// both the structured verification report and every rasterized layer bitmap.
#[derive(Debug, Clone)]
pub struct VisualVerificationResult {
    pub report: VisualVerificationReport,
    pub layers: RasterizedLayers,
}

impl VisualVerificationResult {
    /// Renders a composite RGBA inspection image for the requested PCB side (top-down Y).
    pub fn render_composite(&self, side: CompositeSide) -> RgbaImage {
        let w = self.layers.outline_interior.width;
        let h = self.layers.outline_interior.height;
        let mut pixels = vec![0u8; w * h * 4];

        let (copper, pads, mask, silk, paste) = match side {
            CompositeSide::Top => (
                &self.layers.top_copper,
                &self.layers.top_pads,
                &self.layers.top_mask,
                &self.layers.top_silk,
                &self.layers.top_paste,
            ),
            CompositeSide::Bottom => (
                &self.layers.bottom_copper,
                &self.layers.bottom_pads,
                &self.layers.bottom_mask,
                &self.layers.bottom_silk,
                &self.layers.bottom_paste,
            ),
        };

        for img_y in 0..h {
            // Flip Y so row 0 is +Y max (top of board).
            let src_y = h - 1 - img_y;
            for x in 0..w {
                let inside = self.layers.outline_interior.get(x, src_y) != 0;
                let is_outline = self.layers.outline.get(x, src_y) != 0;
                let has_copper = copper.get(x, src_y) != 0;
                let has_pad = pads.get(x, src_y) != 0;
                let has_mask_open = mask.get(x, src_y) != 0;
                let has_silk = silk.get(x, src_y) != 0;
                let has_paste = paste.get(x, src_y) != 0;
                let has_drill = self.layers.pth_drills.get(x, src_y) != 0
                    || self.layers.npth_drills.get(x, src_y) != 0;

                let mut color: [u8; 4] = if inside {
                    // Solder-mask green FR-4 substrate
                    [18, 84, 42, 255]
                } else {
                    // Background outside board outline
                    [24, 28, 34, 255]
                };

                if has_copper {
                    if has_mask_open {
                        // Exposed HASL/ENIG gold pad
                        color = [224, 186, 78, 255];
                    } else {
                        // Copper trace or copper-zone pour under solder mask
                        color = [42, 142, 72, 255];
                    }
                } else if has_mask_open && inside {
                    // Bare FR-4 exposed inside mask opening margin
                    color = [116, 108, 62, 255];
                }

                if has_paste {
                    // Subtle solder-paste silver highlight
                    color = [192, 198, 206, 255];
                }

                if has_silk {
                    if has_pad || has_mask_open {
                        // Defect highlight: silk-over-pad/mask in bright red
                        color = [255, 36, 36, 255];
                    } else {
                        // Crisp white silkscreen ink
                        color = [245, 245, 245, 255];
                    }
                }

                if is_outline {
                    color = [240, 220, 60, 255];
                }

                if has_drill {
                    color = [12, 14, 18, 255];
                }

                let dst = (img_y * w + x) * 4;
                pixels[dst..dst + 4].copy_from_slice(&color);
            }
        }

        RgbaImage {
            width: w,
            height: h,
            pixels,
        }
    }
}

/// Convenience entry point that extracts only the raw Gerber/Excellon strings from `pkg`
/// and runs the independent visual verifier.
pub fn verify_fab_package_visually(
    pkg: &FabPackage,
    options: &VisualVerifyOptions,
) -> Result<VisualVerificationResult, EdaError> {
    verify_gerber_layers(&GerberLayerSet::from_fab_package(pkg), options)
}

/// Fail-closed visual verification returning `Err(EdaError::RoundTripMismatch)` when any
/// visual, alignment, containment, drill, or silk-over-pad defect is detected.
pub fn enforce_visual_verification(
    pkg: &FabPackage,
    options: &VisualVerifyOptions,
) -> Result<VisualVerificationResult, EdaError> {
    let result = verify_fab_package_visually(pkg, options)?;
    if !result.report.passed {
        let preview: Vec<String> = result
            .report
            .defects
            .iter()
            .take(5)
            .map(|d| format!("[{:?}] {}: {}", d.kind, d.layer, d.detail))
            .collect();
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "independent Gerber/Excellon visual verifier found {} defect(s): {}",
                result.report.defects.len(),
                preview.join("; ")
            ),
        });
    }
    Ok(result)
}

/// Runs the independent RS-274X/X2 + Excellon parser, rasterizer, and alignment/overlap
/// verifier on raw layer strings.
pub fn verify_gerber_layers(
    layers_in: &GerberLayerSet<'_>,
    options: &VisualVerifyOptions,
) -> Result<VisualVerificationResult, EdaError> {
    options.validate()?;

    let gtl = parse_gerber_independent(layers_in.top_copper)?;
    let gbl = parse_gerber_independent(layers_in.bottom_copper)?;
    let gts = parse_gerber_independent(layers_in.top_mask)?;
    let gbs = parse_gerber_independent(layers_in.bottom_mask)?;
    let gto = parse_gerber_independent(layers_in.top_silk)?;
    let gbo = parse_gerber_independent(layers_in.bottom_silk)?;
    let gtp = parse_gerber_independent(layers_in.top_paste)?;
    let gbp = parse_gerber_independent(layers_in.bottom_paste)?;
    let gko = parse_gerber_independent(layers_in.board_outline)?;

    let pth = parse_excellon_independent(layers_in.pth_drill)?;
    let npth = parse_excellon_independent(layers_in.npth_drill)?;

    let mut defects: Vec<VisualDefect> = Vec::new();

    // 1. Reconstruct and validate board outline polygon & scale from GKO draws.
    let outline_loop = extract_outline_polygon(&gko, &mut defects);
    let (board_min, board_max) = outline_bounds(&gko, &outline_loop)?;
    let board_w = board_max[0] - board_min[0];
    let board_h = board_max[1] - board_min[1];
    if board_w <= 1e-3 || board_h <= 1e-3 {
        defects.push(VisualDefect {
            kind: VisualDefectKind::OpenOrInvalidOutline,
            layer: "board_outline".to_string(),
            location_mm: board_min,
            measured_mm: board_w.min(board_h),
            detail: format!(
                "board outline has degenerate dimensions {board_w:.4} x {board_h:.4} mm"
            ),
        });
    }

    // 2. Compute raster canvas dimensions from board outline + margin at configured DPI.
    let px_per_mm = options.dpi / INCH_TO_MM;
    let origin = [
        board_min[0] - options.border_margin_mm,
        board_min[1] - options.border_margin_mm,
    ];
    let span_x = board_w + 2.0 * options.border_margin_mm;
    let span_y = board_h + 2.0 * options.border_margin_mm;
    let bmp_w = (span_x * px_per_mm).ceil().max(1.0) as usize;
    let bmp_h = (span_y * px_per_mm).ceil().max(1.0) as usize;
    let total_px = bmp_w.saturating_mul(bmp_h);
    if total_px > options.max_pixels {
        return Err(EdaError::resource_limit(format!(
            "raster dimensions {bmp_w}x{bmp_h} ({total_px} px) exceed max_pixels {}",
            options.max_pixels
        )));
    }
    let grid = RasterGrid {
        width: bmp_w,
        height: bmp_h,
        dpi: options.dpi,
        origin_mm: origin,
        mm_per_px: 1.0 / px_per_mm,
    };

    // 3. Rasterize every layer independently.
    let mut top_copper_bmp = grid.new_bitmap();
    let mut bot_copper_bmp = grid.new_bitmap();
    let mut top_pads_bmp = grid.new_bitmap();
    let mut bot_pads_bmp = grid.new_bitmap();
    let mut top_mask_bmp = grid.new_bitmap();
    let mut bot_mask_bmp = grid.new_bitmap();
    let mut top_silk_bmp = grid.new_bitmap();
    let mut bot_silk_bmp = grid.new_bitmap();
    let mut top_paste_bmp = grid.new_bitmap();
    let mut bot_paste_bmp = grid.new_bitmap();
    let mut outline_bmp = grid.new_bitmap();
    let mut outline_interior_bmp = grid.new_bitmap();
    let mut pth_bmp = grid.new_bitmap();
    let mut npth_bmp = grid.new_bitmap();

    rasterize_gerber(&gtl, &grid, &mut top_copper_bmp);
    rasterize_gerber(&gbl, &grid, &mut bot_copper_bmp);
    rasterize_component_pads(&gtl, &grid, &mut top_pads_bmp);
    rasterize_component_pads(&gbl, &grid, &mut bot_pads_bmp);
    rasterize_gerber(&gts, &grid, &mut top_mask_bmp);
    rasterize_gerber(&gbs, &grid, &mut bot_mask_bmp);
    rasterize_gerber(&gto, &grid, &mut top_silk_bmp);
    rasterize_gerber(&gbo, &grid, &mut bot_silk_bmp);
    rasterize_gerber(&gtp, &grid, &mut top_paste_bmp);
    rasterize_gerber(&gbp, &grid, &mut bot_paste_bmp);
    rasterize_gerber(&gko, &grid, &mut outline_bmp);
    if outline_loop.len() >= 3 {
        rasterize_polygon(&outline_loop, &grid, &mut outline_interior_bmp, 1);
    }
    rasterize_drills(&pth, &grid, &mut pth_bmp);
    rasterize_drills(&npth, &grid, &mut npth_bmp);

    // 4. Board outline containment check (geometry + raster).
    let outline_poly_opt = (outline_loop.len() >= 3).then_some(outline_loop.as_slice());
    for (name, layer) in [
        ("top_copper", &gtl),
        ("bottom_copper", &gbl),
        ("top_mask", &gts),
        ("bottom_mask", &gbs),
        ("top_silk", &gto),
        ("bottom_silk", &gbo),
        ("top_paste", &gtp),
        ("bottom_paste", &gbp),
    ] {
        check_gerber_outline_containment(
            name,
            layer,
            board_min,
            board_max,
            outline_poly_opt,
            options.outline_containment_tol_mm,
            &mut defects,
        );
    }
    check_drills_outline_containment(
        "pth_drill",
        &pth,
        board_min,
        board_max,
        outline_poly_opt,
        options.outline_containment_tol_mm,
        &mut defects,
    );
    check_drills_outline_containment(
        "npth_drill",
        &npth,
        board_min,
        board_max,
        outline_poly_opt,
        options.outline_containment_tol_mm,
        &mut defects,
    );

    let mut outside_outline_pixels = 0usize;
    if outline_loop.len() >= 3 {
        for bmp in [
            &top_copper_bmp,
            &bot_copper_bmp,
            &top_mask_bmp,
            &bot_mask_bmp,
            &top_silk_bmp,
            &bot_silk_bmp,
            &top_paste_bmp,
            &bot_paste_bmp,
            &pth_bmp,
            &npth_bmp,
        ] {
            for (i, &p) in bmp.pixels.iter().enumerate() {
                if p != 0 && outline_interior_bmp.pixels[i] == 0 && outline_bmp.pixels[i] == 0 {
                    outside_outline_pixels += 1;
                }
            }
        }
        if outside_outline_pixels > 0
            && !defects
                .iter()
                .any(|d| d.kind == VisualDefectKind::OutsideBoardOutline)
        {
            defects.push(VisualDefect {
                kind: VisualDefectKind::OutsideBoardOutline,
                layer: "raster".to_string(),
                location_mm: board_min,
                measured_mm: outside_outline_pixels as f64,
                detail: format!(
                    "{outside_outline_pixels} rasterized feature pixel(s) fall outside the board outline"
                ),
            });
        }
    }

    // 5. Pad-to-mask opening alignment check (Top and Bottom).
    let (top_pads_checked, top_pads_aligned, top_mask_err) = check_pad_to_mask_alignment(
        "top",
        &gtl,
        &gts,
        &grid,
        &top_mask_bmp,
        options.max_pad_mask_offset_mm,
        &mut defects,
    );
    let (bottom_pads_checked, bottom_pads_aligned, bot_mask_err) = check_pad_to_mask_alignment(
        "bottom",
        &gbl,
        &gbs,
        &grid,
        &bot_mask_bmp,
        options.max_pad_mask_offset_mm,
        &mut defects,
    );
    let total_pads = top_pads_checked + bottom_pads_checked;
    let total_aligned_pads = top_pads_aligned + bottom_pads_aligned;
    let pad_mask_alignment_ratio = if total_pads == 0 {
        1.0
    } else {
        total_aligned_pads as f64 / total_pads as f64
    };
    let max_pad_mask_offset_mm = top_mask_err.max(bot_mask_err);

    // 6. Drill-to-pad concentricity check (PTH) & NPTH copper clearance check.
    let (pth_aligned, max_drill_offset_mm) =
        check_pth_drill_concentricity(&pth, &gtl, &gbl, options.max_drill_offset_mm, &mut defects);
    check_npth_no_copper_overlap(
        &npth,
        &gtl,
        &gbl,
        &npth_bmp,
        &top_copper_bmp,
        &bot_copper_bmp,
        &mut defects,
    );
    let drill_alignment_ratio = if pth.hits.is_empty() {
        1.0
    } else {
        pth_aligned as f64 / pth.hits.len() as f64
    };

    // 7. Zero silk-over-pad & silk-over-mask overlap check (both pixel-level and exact geometry).
    let top_silk_over_pad_pixels =
        count_silk_over_pad_or_mask_pixels(&top_silk_bmp, &top_pads_bmp, &top_mask_bmp);
    let bottom_silk_over_pad_pixels =
        count_silk_over_pad_or_mask_pixels(&bot_silk_bmp, &bot_pads_bmp, &bot_mask_bmp);
    let total_silk_over_pad_pixels = top_silk_over_pad_pixels + bottom_silk_over_pad_pixels;

    check_silk_over_pad_geometry(
        "top_silk",
        &gto,
        &gtl,
        &gts,
        &pth,
        &npth,
        top_silk_over_pad_pixels,
        &mut defects,
    );
    check_silk_over_pad_geometry(
        "bottom_silk",
        &gbo,
        &gbl,
        &gbs,
        &pth,
        &npth,
        bottom_silk_over_pad_pixels,
        &mut defects,
    );

    let report = VisualVerificationReport {
        passed: defects.is_empty(),
        dpi: options.dpi,
        bitmap_width: bmp_w,
        bitmap_height: bmp_h,
        board_min_mm: board_min,
        board_max_mm: board_max,
        board_width_mm: board_w,
        board_height_mm: board_h,
        top_pads_checked,
        top_pads_aligned,
        bottom_pads_checked,
        bottom_pads_aligned,
        pad_mask_alignment_ratio,
        max_pad_mask_offset_mm,
        pth_drills_checked: pth.hits.len(),
        pth_drills_aligned: pth_aligned,
        npth_drills_checked: npth.hits.len(),
        drill_alignment_ratio,
        max_drill_offset_mm,
        top_silk_over_pad_pixels,
        bottom_silk_over_pad_pixels,
        total_silk_over_pad_pixels,
        outside_outline_pixels,
        top_copper_regions: gtl.regions.len(),
        bottom_copper_regions: gbl.regions.len(),
        defects,
    };

    Ok(VisualVerificationResult {
        report,
        layers: RasterizedLayers {
            top_copper: top_copper_bmp,
            bottom_copper: bot_copper_bmp,
            top_pads: top_pads_bmp,
            bottom_pads: bot_pads_bmp,
            top_mask: top_mask_bmp,
            bottom_mask: bot_mask_bmp,
            top_silk: top_silk_bmp,
            bottom_silk: bot_silk_bmp,
            top_paste: top_paste_bmp,
            bottom_paste: bot_paste_bmp,
            outline: outline_bmp,
            outline_interior: outline_interior_bmp,
            pth_drills: pth_bmp,
            npth_drills: npth_bmp,
        },
    })
}

// --- Independent RS-274X/X2 & Excellon data structures and parsers ---

#[derive(Debug, Clone, Copy)]
enum IndShape {
    Circle(f64),
    Rect(f64, f64),
    Oblong(f64, f64),
}

impl IndShape {
    fn half_extents(self) -> (f64, f64) {
        match self {
            Self::Circle(d) => (d * 0.5, d * 0.5),
            Self::Rect(w, h) | Self::Oblong(w, h) => (w * 0.5, h * 0.5),
        }
    }

    fn min_dim(self) -> f64 {
        match self {
            Self::Circle(d) => d,
            Self::Rect(w, h) | Self::Oblong(w, h) => w.min(h),
        }
    }

    fn covers(self, inner: Self, tol: f64) -> bool {
        let (ow, oh) = self.half_extents();
        let (iw, ih) = inner.half_extents();
        ow + tol >= iw && oh + tol >= ih
    }
}

#[derive(Debug, Clone)]
struct IndDraw {
    start: [f64; 2],
    end: [f64; 2],
    width_mm: f64,
    dark: bool,
}

#[derive(Debug, Clone)]
struct IndFlash {
    center: [f64; 2],
    shape: IndShape,
    aper_function: Option<String>,
    dark: bool,
}

impl IndFlash {
    fn is_via_pad(&self) -> bool {
        self.aper_function.as_deref() == Some("ViaPad")
    }
}

#[derive(Debug, Clone)]
struct IndRegion {
    vertices: Vec<[f64; 2]>,
    dark: bool,
}

#[derive(Debug, Clone)]
struct IndGerber {
    draws: Vec<IndDraw>,
    flashes: Vec<IndFlash>,
    regions: Vec<IndRegion>,
}

#[derive(Debug, Clone, Copy)]
struct IndDrillHit {
    x_mm: f64,
    y_mm: f64,
    diameter_mm: f64,
}

#[derive(Debug, Clone)]
struct IndExcellon {
    hits: Vec<IndDrillHit>,
}

fn parse_gerber_independent(src: &str) -> Result<IndGerber, EdaError> {
    if src.trim().is_empty() {
        return Err(EdaError::GerberFormat {
            line: 1,
            detail: "independent verifier: empty Gerber input".to_string(),
        });
    }

    let mut scale_to_mm: Option<f64> = None;
    let mut x_dec: Option<u32> = None;
    let mut y_dec: Option<u32> = None;
    let mut polarity_dark = true;
    let mut seen_eof = false;
    let mut apertures: BTreeMap<u32, (IndShape, Option<String>)> = BTreeMap::new();
    let mut current_aper_fn: Option<String> = None;
    let mut active_d: Option<u32> = None;
    let mut cur_x = 0.0f64;
    let mut cur_y = 0.0f64;
    let mut in_region = false;
    let mut region_ring: Vec<[f64; 2]> = Vec::new();

    let mut draws = Vec::new();
    let mut flashes = Vec::new();
    let mut regions = Vec::new();

    for (idx, raw) in src.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if seen_eof {
            return Err(EdaError::GerberFormat {
                line: line_no,
                detail: format!("independent verifier: trailing statement `{line}` after M02*"),
            });
        }

        if line.starts_with('%') {
            if !line.ends_with("*%") || line.len() < 4 {
                return Err(EdaError::GerberFormat {
                    line: line_no,
                    detail: format!("independent verifier: malformed extended command `{line}`"),
                });
            }
            let body = &line[1..line.len() - 2];
            if let Some(fs) = body.strip_prefix("FSLA") {
                let (xd, yd) = parse_fsla(fs, line_no)?;
                x_dec = Some(xd);
                y_dec = Some(yd);
            } else if body == "MOMM" {
                scale_to_mm = Some(1.0);
            } else if body == "MOIN" {
                scale_to_mm = Some(INCH_TO_MM);
            } else if body == "LPD" {
                polarity_dark = true;
            } else if body == "LPC" {
                polarity_dark = false;
            } else if let Some(tf) = body.strip_prefix("TF") {
                let (name, _) = tf.split_once(',').unwrap_or((tf, ""));
                if name.strip_prefix('.').unwrap_or(name).trim().is_empty() {
                    return Err(EdaError::GerberFormat {
                        line: line_no,
                        detail: format!("independent verifier: empty TF attribute in `{line}`"),
                    });
                }
            } else if let Some(ta) = body.strip_prefix("TA") {
                let (name, val) = ta.split_once(',').unwrap_or((ta, ""));
                let trimmed = name.strip_prefix('.').unwrap_or(name).trim();
                if trimmed.is_empty() {
                    return Err(EdaError::GerberFormat {
                        line: line_no,
                        detail: format!("independent verifier: empty TA attribute in `{line}`"),
                    });
                }
                if name == ".AperFunction" {
                    current_aper_fn = Some(val.to_string());
                }
            } else if let Some(td) = body.strip_prefix("TD") {
                if td.is_empty() || td == ".AperFunction" || td == "AperFunction" {
                    current_aper_fn = None;
                }
            } else if let Some(to) = body.strip_prefix("TO") {
                let (name, _) = to.split_once(',').unwrap_or((to, ""));
                if name.strip_prefix('.').unwrap_or(name).trim().is_empty() {
                    return Err(EdaError::GerberFormat {
                        line: line_no,
                        detail: format!("independent verifier: empty TO attribute in `{line}`"),
                    });
                }
            } else if let Some(add) = body.strip_prefix("ADD") {
                let unit_scale = scale_to_mm.unwrap_or(1.0);
                let (d_code, shape) = parse_add_independent(add, unit_scale, line_no)?;
                apertures.insert(d_code, (shape, current_aper_fn.clone()));
            } else {
                return Err(EdaError::GerberFormat {
                    line: line_no,
                    detail: format!(
                        "independent verifier: unsupported Gerber extended command `%{body}*%`"
                    ),
                });
            }
            continue;
        }

        if !line.ends_with('*') {
            return Err(EdaError::GerberFormat {
                line: line_no,
                detail: format!("independent verifier: missing `*` on `{line}`"),
            });
        }
        let stmt = &line[..line.len() - 1];
        if stmt.starts_with("G04") || stmt == "G01" {
            continue;
        }
        if stmt == "G36" {
            if in_region {
                return Err(EdaError::GerberFormat {
                    line: line_no,
                    detail: "independent verifier: nested G36*".to_string(),
                });
            }
            in_region = true;
            region_ring.clear();
            continue;
        }
        if stmt == "G37" {
            if !in_region {
                return Err(EdaError::GerberFormat {
                    line: line_no,
                    detail: "independent verifier: unmatched G37*".to_string(),
                });
            }
            finish_ind_region(&mut region_ring, &mut regions, polarity_dark, line_no)?;
            in_region = false;
            continue;
        }
        if stmt == "M02" {
            if in_region {
                return Err(EdaError::GerberFormat {
                    line: line_no,
                    detail: "independent verifier: unclosed G36* at M02*".to_string(),
                });
            }
            seen_eof = true;
            continue;
        }
        if let Some(d_str) = stmt.strip_prefix('D')
            && !d_str.is_empty()
            && d_str.chars().all(|c| c.is_ascii_digit())
        {
            let d_code: u32 = d_str.parse().map_err(|_| EdaError::GerberFormat {
                line: line_no,
                detail: format!("independent verifier: invalid D-code `{stmt}`"),
            })?;
            if !apertures.contains_key(&d_code) {
                return Err(EdaError::GerberFormat {
                    line: line_no,
                    detail: format!("independent verifier: undefined aperture D{d_code}"),
                });
            }
            active_d = Some(d_code);
            continue;
        }
        if stmt.starts_with('X') || stmt.starts_with('Y') {
            let xd = x_dec.ok_or_else(|| EdaError::GerberFormat {
                line: line_no,
                detail: "independent verifier: coordinates before %FSLA*%".to_string(),
            })?;
            let yd = y_dec.unwrap_or(xd);
            let unit_scale = scale_to_mm.ok_or_else(|| EdaError::GerberFormat {
                line: line_no,
                detail: "independent verifier: coordinates before %MOMM*%/MOIN".to_string(),
            })?;
            let (nx, ny, d_op) = parse_coord_stmt(stmt, cur_x, cur_y, xd, yd, unit_scale, line_no)?;
            if in_region {
                match d_op {
                    1 => {
                        if region_ring.is_empty() {
                            region_ring.push([cur_x, cur_y]);
                        }
                        region_ring.push([nx, ny]);
                    }
                    2 => {
                        if !region_ring.is_empty() {
                            finish_ind_region(
                                &mut region_ring,
                                &mut regions,
                                polarity_dark,
                                line_no,
                            )?;
                        }
                        region_ring.push([nx, ny]);
                    }
                    _ => {
                        return Err(EdaError::GerberFormat {
                            line: line_no,
                            detail: format!(
                                "independent verifier: unsupported D{d_op:02} in G36 region"
                            ),
                        });
                    }
                }
            } else {
                let d_code = active_d.ok_or_else(|| EdaError::GerberFormat {
                    line: line_no,
                    detail: "independent verifier: graphics before aperture selection".to_string(),
                })?;
                let (shape, ref aper_fn) = apertures[&d_code];
                match d_op {
                    1 => {
                        let IndShape::Circle(w) = shape else {
                            return Err(EdaError::GerberFormat {
                                line: line_no,
                                detail: "independent verifier: D01 requires circular aperture"
                                    .to_string(),
                            });
                        };
                        draws.push(IndDraw {
                            start: [cur_x, cur_y],
                            end: [nx, ny],
                            width_mm: w,
                            dark: polarity_dark,
                        });
                    }
                    2 => {}
                    3 => {
                        flashes.push(IndFlash {
                            center: [nx, ny],
                            shape,
                            aper_function: aper_fn.clone(),
                            dark: polarity_dark,
                        });
                    }
                    _ => {
                        return Err(EdaError::GerberFormat {
                            line: line_no,
                            detail: format!("independent verifier: unsupported D{d_op:02}"),
                        });
                    }
                }
            }
            cur_x = nx;
            cur_y = ny;
            continue;
        }
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: unrecognized Gerber statement `{line}`"),
        });
    }

    if !seen_eof || x_dec.is_none() || scale_to_mm.is_none() {
        return Err(EdaError::GerberFormat {
            line: 1,
            detail: "independent verifier: incomplete Gerber file (missing FSLA, unit, or M02*)"
                .to_string(),
        });
    }

    Ok(IndGerber {
        draws,
        flashes,
        regions,
    })
}

fn finish_ind_region(
    ring: &mut Vec<[f64; 2]>,
    regions: &mut Vec<IndRegion>,
    dark: bool,
    line_no: usize,
) -> Result<(), EdaError> {
    if ring.is_empty() {
        return Ok(());
    }
    if ring.len() < 4 {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: "independent verifier: region contour has fewer than 3 edges".to_string(),
        });
    }
    let first = ring[0];
    let last = *ring.last().unwrap();
    if (first[0] - last[0]).abs() > 1e-4 || (first[1] - last[1]).abs() > 1e-4 {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: "independent verifier: unclosed region contour".to_string(),
        });
    }
    ring.pop();
    regions.push(IndRegion {
        vertices: std::mem::take(ring),
        dark,
    });
    Ok(())
}

fn parse_fsla(body: &str, line_no: usize) -> Result<(u32, u32), EdaError> {
    let Some(rest) = body.strip_prefix('X') else {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: invalid FSLA `{body}`"),
        });
    };
    let Some((xp, yp)) = rest.split_once('Y') else {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: invalid FSLA `{body}`"),
        });
    };
    if xp.len() != 2 || yp.len() != 2 {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: invalid FSLA digits `{body}`"),
        });
    }
    let xd = xp.as_bytes()[1].wrapping_sub(b'0') as u32;
    let yd = yp.as_bytes()[1].wrapping_sub(b'0') as u32;
    if !(1..=9).contains(&xd) || !(1..=9).contains(&yd) {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: out-of-range FSLA `{body}`"),
        });
    }
    Ok((xd, yd))
}

fn parse_add_independent(
    body: &str,
    unit_scale: f64,
    line_no: usize,
) -> Result<(u32, IndShape), EdaError> {
    let split = body
        .char_indices()
        .find(|(_, ch)| !ch.is_ascii_digit())
        .map(|(i, _)| i)
        .unwrap_or(0);
    if split == 0 {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: bad ADD `{body}`"),
        });
    }
    let d_code: u32 = body[..split].parse().map_err(|_| EdaError::GerberFormat {
        line: line_no,
        detail: format!("independent verifier: bad aperture code in `{body}`"),
    })?;
    let Some((kind, params)) = body[split..].split_once(',') else {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: missing params in `{body}`"),
        });
    };
    let parse_dim = |s: &str| -> Result<f64, EdaError> {
        let v: f64 = s.parse().map_err(|_| EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: invalid aperture dimension `{s}`"),
        })?;
        let mm = v * unit_scale;
        if !mm.is_finite() || mm <= 0.0 {
            return Err(EdaError::GerberFormat {
                line: line_no,
                detail: format!("independent verifier: non-positive aperture dimension `{s}`"),
            });
        }
        Ok(mm)
    };
    let shape = match kind {
        "C" => IndShape::Circle(parse_dim(params)?),
        "R" => {
            let (w, h) = params
                .split_once('X')
                .ok_or_else(|| EdaError::GerberFormat {
                    line: line_no,
                    detail: format!("independent verifier: malformed rect `{params}`"),
                })?;
            IndShape::Rect(parse_dim(w)?, parse_dim(h)?)
        }
        "O" => {
            let (w, h) = params
                .split_once('X')
                .ok_or_else(|| EdaError::GerberFormat {
                    line: line_no,
                    detail: format!("independent verifier: malformed oblong `{params}`"),
                })?;
            IndShape::Oblong(parse_dim(w)?, parse_dim(h)?)
        }
        _ => {
            return Err(EdaError::GerberFormat {
                line: line_no,
                detail: format!("independent verifier: unsupported aperture `{kind}`"),
            });
        }
    };
    Ok((d_code, shape))
}

fn parse_coord_stmt(
    stmt: &str,
    cur_x: f64,
    cur_y: f64,
    x_dec: u32,
    y_dec: u32,
    unit_scale: f64,
    line_no: usize,
) -> Result<(f64, f64, u32), EdaError> {
    let Some(d_pos) = stmt.rfind('D') else {
        return Err(EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: missing D-op in `{stmt}`"),
        });
    };
    let d_op: u32 = stmt[d_pos + 1..]
        .parse()
        .map_err(|_| EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: invalid D-op in `{stmt}`"),
        })?;
    let coords = &stmt[..d_pos];
    let x_scale = 10f64.powi(x_dec as i32);
    let y_scale = 10f64.powi(y_dec as i32);

    let parse_int = |s: &str, scale: f64| -> Result<f64, EdaError> {
        let raw: i64 = s.parse().map_err(|_| EdaError::GerberFormat {
            line: line_no,
            detail: format!("independent verifier: invalid coordinate `{s}`"),
        })?;
        Ok((raw as f64 / scale) * unit_scale)
    };

    let mut nx = cur_x;
    let mut ny = cur_y;
    if let Some(rest) = coords.strip_prefix('X') {
        if let Some((xs, ys)) = rest.split_once('Y') {
            nx = parse_int(xs, x_scale)?;
            ny = parse_int(ys, y_scale)?;
        } else {
            nx = parse_int(rest, x_scale)?;
        }
    } else if let Some(ys) = coords.strip_prefix('Y') {
        ny = parse_int(ys, y_scale)?;
    }
    Ok((nx, ny, d_op))
}

fn parse_excellon_independent(src: &str) -> Result<IndExcellon, EdaError> {
    if src.trim().is_empty() {
        return Err(EdaError::ExcellonFormat {
            line: 1,
            detail: "independent verifier: empty Excellon input".to_string(),
        });
    }
    let mut in_header = false;
    let mut seen_m48 = false;
    let mut seen_m30 = false;
    let mut unit_scale = 1.0f64;
    let mut tools: BTreeMap<u32, f64> = BTreeMap::new();
    let mut active_tool: Option<u32> = None;
    let mut hits = Vec::new();

    for (idx, raw) in src.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if !seen_m48 {
            if line == "M48" {
                seen_m48 = true;
                in_header = true;
                continue;
            }
            return Err(EdaError::ExcellonFormat {
                line: line_no,
                detail: format!("independent verifier: expected M48, got `{line}`"),
            });
        }
        if in_header {
            if line == "%" {
                in_header = false;
                continue;
            }
            if line.starts_with("METRIC") {
                unit_scale = 1.0;
                continue;
            }
            if line.starts_with("INCH") {
                unit_scale = INCH_TO_MM;
                continue;
            }
            if let Some(rest) = line.strip_prefix('T')
                && let Some((ts, cs)) = rest.split_once('C')
            {
                let tn: u32 = ts.parse().map_err(|_| EdaError::ExcellonFormat {
                    line: line_no,
                    detail: format!("independent verifier: bad tool `{line}`"),
                })?;
                let d: f64 = cs.parse().map_err(|_| EdaError::ExcellonFormat {
                    line: line_no,
                    detail: format!("independent verifier: bad diameter `{line}`"),
                })?;
                let d_mm = d * unit_scale;
                if !d.is_finite() || !d_mm.is_finite() || d_mm <= 0.0 {
                    return Err(EdaError::ExcellonFormat {
                        line: line_no,
                        detail: format!(
                            "independent verifier: non-positive tool diameter `{line}`"
                        ),
                    });
                }
                tools.insert(tn, d_mm);
                continue;
            }
            return Err(EdaError::ExcellonFormat {
                line: line_no,
                detail: format!("independent verifier: unrecognized header `{line}`"),
            });
        }

        if line == "G90" {
            continue;
        }
        if line == "M71" {
            unit_scale = 1.0;
            continue;
        }
        if line == "M72" {
            unit_scale = INCH_TO_MM;
            continue;
        }
        if line == "M30" {
            seen_m30 = true;
            continue;
        }
        if let Some(ts) = line.strip_prefix('T')
            && !ts.is_empty()
            && ts.chars().all(|c| c.is_ascii_digit())
        {
            let tn: u32 = ts.parse().map_err(|_| EdaError::ExcellonFormat {
                line: line_no,
                detail: format!("independent verifier: bad tool select `{line}`"),
            })?;
            if !tools.contains_key(&tn) {
                return Err(EdaError::ExcellonFormat {
                    line: line_no,
                    detail: format!("independent verifier: unknown tool T{tn:02}"),
                });
            }
            active_tool = Some(tn);
            continue;
        }
        if let Some(rest) = line.strip_prefix('X') {
            let Some((xs, ys)) = rest.split_once('Y') else {
                return Err(EdaError::ExcellonFormat {
                    line: line_no,
                    detail: format!("independent verifier: bad drill hit `{line}`"),
                });
            };
            let x: f64 = xs.parse().map_err(|_| EdaError::ExcellonFormat {
                line: line_no,
                detail: format!("independent verifier: bad X `{xs}`"),
            })?;
            let y: f64 = ys.parse().map_err(|_| EdaError::ExcellonFormat {
                line: line_no,
                detail: format!("independent verifier: bad Y `{ys}`"),
            })?;
            let x_mm = x * unit_scale;
            let y_mm = y * unit_scale;
            if !x.is_finite() || !y.is_finite() || !x_mm.is_finite() || !y_mm.is_finite() {
                return Err(EdaError::ExcellonFormat {
                    line: line_no,
                    detail: format!("independent verifier: non-finite drill coordinates `{line}`"),
                });
            }
            let tn = active_tool.ok_or_else(|| EdaError::ExcellonFormat {
                line: line_no,
                detail: "independent verifier: drill hit before tool select".to_string(),
            })?;
            hits.push(IndDrillHit {
                x_mm,
                y_mm,
                diameter_mm: tools[&tn],
            });
            continue;
        }
        return Err(EdaError::ExcellonFormat {
            line: line_no,
            detail: format!("independent verifier: unrecognized Excellon line `{line}`"),
        });
    }

    if !seen_m48 || in_header || !seen_m30 {
        return Err(EdaError::ExcellonFormat {
            line: 1,
            detail: "independent verifier: incomplete Excellon file".to_string(),
        });
    }
    Ok(IndExcellon { hits })
}

// --- Independent Rasterizer ---

struct RasterGrid {
    width: usize,
    height: usize,
    dpi: f64,
    origin_mm: [f64; 2],
    mm_per_px: f64,
}

impl RasterGrid {
    fn new_bitmap(&self) -> LayerBitmap {
        LayerBitmap::new(self.width, self.height, self.dpi, self.origin_mm)
    }

    fn px_center(&self, ix: usize, iy: usize) -> [f64; 2] {
        [
            self.origin_mm[0] + (ix as f64 + 0.5) * self.mm_per_px,
            self.origin_mm[1] + (iy as f64 + 0.5) * self.mm_per_px,
        ]
    }

    fn aabb_to_px(&self, min: [f64; 2], max: [f64; 2]) -> Option<(usize, usize, usize, usize)> {
        let x0 = ((min[0] - self.origin_mm[0]) / self.mm_per_px).floor() as isize;
        let x1 = ((max[0] - self.origin_mm[0]) / self.mm_per_px).ceil() as isize;
        let y0 = ((min[1] - self.origin_mm[1]) / self.mm_per_px).floor() as isize;
        let y1 = ((max[1] - self.origin_mm[1]) / self.mm_per_px).ceil() as isize;
        if x1 < 0 || y1 < 0 || x0 >= self.width as isize || y0 >= self.height as isize {
            return None;
        }
        Some((
            x0.max(0) as usize,
            (x1.min(self.width as isize - 1)) as usize,
            y0.max(0) as usize,
            (y1.min(self.height as isize - 1)) as usize,
        ))
    }
}

fn rasterize_gerber(gerber: &IndGerber, grid: &RasterGrid, bmp: &mut LayerBitmap) {
    for draw in &gerber.draws {
        let val = u8::from(draw.dark);
        rasterize_capsule(draw.start, draw.end, draw.width_mm * 0.5, grid, bmp, val);
    }
    for flash in &gerber.flashes {
        let val = u8::from(flash.dark);
        rasterize_shape(flash.center, flash.shape, grid, bmp, val);
    }
    for region in &gerber.regions {
        let val = u8::from(region.dark);
        rasterize_polygon(&region.vertices, grid, bmp, val);
    }
}

fn rasterize_component_pads(gerber: &IndGerber, grid: &RasterGrid, bmp: &mut LayerBitmap) {
    for flash in &gerber.flashes {
        if flash.dark && !flash.is_via_pad() {
            rasterize_shape(flash.center, flash.shape, grid, bmp, 1);
        }
    }
}

fn rasterize_drills(excellon: &IndExcellon, grid: &RasterGrid, bmp: &mut LayerBitmap) {
    for hit in &excellon.hits {
        rasterize_shape(
            [hit.x_mm, hit.y_mm],
            IndShape::Circle(hit.diameter_mm),
            grid,
            bmp,
            1,
        );
    }
}

fn visit_shape_pixels(
    center: [f64; 2],
    shape: IndShape,
    grid: &RasterGrid,
    mut f: impl FnMut(usize, usize),
) {
    match shape {
        IndShape::Circle(d) => {
            let r = d * 0.5;
            let Some((x0, x1, y0, y1)) = grid.aabb_to_px(
                [center[0] - r, center[1] - r],
                [center[0] + r, center[1] + r],
            ) else {
                return;
            };
            let r2 = r * r;
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let p = grid.px_center(x, y);
                    let dx = p[0] - center[0];
                    let dy = p[1] - center[1];
                    if dx * dx + dy * dy <= r2 {
                        f(x, y);
                    }
                }
            }
        }
        IndShape::Rect(w, h) => {
            let hw = w * 0.5;
            let hh = h * 0.5;
            let min = [center[0] - hw, center[1] - hh];
            let max = [center[0] + hw, center[1] + hh];
            let Some((x0, x1, y0, y1)) = grid.aabb_to_px(min, max) else {
                return;
            };
            for y in y0..=y1 {
                for x in x0..=x1 {
                    let p = grid.px_center(x, y);
                    if p[0] >= min[0] && p[0] <= max[0] && p[1] >= min[1] && p[1] <= max[1] {
                        f(x, y);
                    }
                }
            }
        }
        IndShape::Oblong(w, h) => {
            if (w - h).abs() <= 1e-12 {
                visit_shape_pixels(center, IndShape::Circle(w), grid, f);
            } else if w > h {
                let half = (w - h) * 0.5;
                visit_capsule_pixels(
                    [center[0] - half, center[1]],
                    [center[0] + half, center[1]],
                    h * 0.5,
                    grid,
                    f,
                );
            } else {
                let half = (h - w) * 0.5;
                visit_capsule_pixels(
                    [center[0], center[1] - half],
                    [center[0], center[1] + half],
                    w * 0.5,
                    grid,
                    f,
                );
            }
        }
    }
}

fn visit_capsule_pixels(
    a: [f64; 2],
    b: [f64; 2],
    radius: f64,
    grid: &RasterGrid,
    mut f: impl FnMut(usize, usize),
) {
    let min = [a[0].min(b[0]) - radius, a[1].min(b[1]) - radius];
    let max = [a[0].max(b[0]) + radius, a[1].max(b[1]) + radius];
    let Some((x0, x1, y0, y1)) = grid.aabb_to_px(min, max) else {
        return;
    };
    let r2 = radius * radius;
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len2 = abx * abx + aby * aby;
    for y in y0..=y1 {
        for x in x0..=x1 {
            let p = grid.px_center(x, y);
            let d2 = if len2 <= 1e-24 {
                let dx = p[0] - a[0];
                let dy = p[1] - a[1];
                dx * dx + dy * dy
            } else {
                let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len2).clamp(0.0, 1.0);
                let dx = p[0] - (a[0] + t * abx);
                let dy = p[1] - (a[1] + t * aby);
                dx * dx + dy * dy
            };
            if d2 <= r2 {
                f(x, y);
            }
        }
    }
}

fn rasterize_shape(
    center: [f64; 2],
    shape: IndShape,
    grid: &RasterGrid,
    bmp: &mut LayerBitmap,
    val: u8,
) {
    visit_shape_pixels(center, shape, grid, |x, y| bmp.set(x, y, val));
}

fn rasterize_capsule(
    a: [f64; 2],
    b: [f64; 2],
    radius: f64,
    grid: &RasterGrid,
    bmp: &mut LayerBitmap,
    val: u8,
) {
    visit_capsule_pixels(a, b, radius, grid, |x, y| bmp.set(x, y, val));
}

fn count_uncovered_pad_pixels(
    center: [f64; 2],
    shape: IndShape,
    grid: &RasterGrid,
    mask_bmp: &LayerBitmap,
) -> usize {
    let mut uncovered = 0usize;
    visit_shape_pixels(center, shape, grid, |x, y| {
        if mask_bmp.get(x, y) == 0 {
            uncovered += 1;
        }
    });
    uncovered
}

fn rasterize_polygon(poly: &[[f64; 2]], grid: &RasterGrid, bmp: &mut LayerBitmap, val: u8) {
    if poly.len() < 3 {
        return;
    }
    let mut min = [f64::INFINITY, f64::INFINITY];
    let mut max = [f64::NEG_INFINITY, f64::NEG_INFINITY];
    for p in poly {
        min[0] = min[0].min(p[0]);
        min[1] = min[1].min(p[1]);
        max[0] = max[0].max(p[0]);
        max[1] = max[1].max(p[1]);
    }
    let Some((x0, x1, y0, y1)) = grid.aabb_to_px(min, max) else {
        return;
    };
    let n = poly.len();
    let mut crossings = Vec::new();
    for y in y0..=y1 {
        let py = grid.origin_mm[1] + (y as f64 + 0.5) * grid.mm_per_px;
        crossings.clear();
        for i in 0..n {
            let a = poly[i];
            let b = poly[(i + 1) % n];
            if (a[1] <= py && b[1] > py) || (b[1] <= py && a[1] > py) {
                let x_hit = a[0] + (py - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
                crossings.push(x_hit);
            }
        }
        crossings.sort_by(|a, b| a.total_cmp(b));
        for pair in crossings.as_chunks::<2>().0 {
            let ix_lo = (((pair[0] - grid.origin_mm[0]) / grid.mm_per_px) - 0.5)
                .ceil()
                .max(x0 as f64) as usize;
            let ix_hi = (((pair[1] - grid.origin_mm[0]) / grid.mm_per_px) - 0.5)
                .floor()
                .min(x1 as f64) as isize;
            if ix_hi >= ix_lo as isize {
                for x in ix_lo..=(ix_hi as usize) {
                    bmp.set(x, y, val);
                }
            }
        }
    }
}

// --- Independent Geometry & Alignment Checks ---

fn pt_dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn pt_seg_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len2 = abx * abx + aby * aby;
    if len2 <= 1e-24 {
        return pt_dist(p, a);
    }
    let t = (((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / len2).clamp(0.0, 1.0);
    (p[0] - (a[0] + t * abx)).hypot(p[1] - (a[1] + t * aby))
}

fn pt_in_poly_tol(p: [f64; 2], poly: &[[f64; 2]], tol: f64) -> bool {
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        if pt_seg_dist(p, a, b) <= tol {
            return true;
        }
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x_cross = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1]);
            if p[0] < x_cross {
                inside = !inside;
            }
        }
    }
    inside
}

fn extract_outline_polygon(gko: &IndGerber, defects: &mut Vec<VisualDefect>) -> Vec<[f64; 2]> {
    let segs: Vec<([f64; 2], [f64; 2])> = gko
        .draws
        .iter()
        .filter(|d| d.dark && pt_dist(d.start, d.end) > 1e-6)
        .map(|d| (d.start, d.end))
        .collect();
    if segs.len() < 3 {
        defects.push(VisualDefect {
            kind: VisualDefectKind::OpenOrInvalidOutline,
            layer: "board_outline".to_string(),
            location_mm: [0.0, 0.0],
            measured_mm: segs.len() as f64,
            detail: format!(
                "board outline requires at least 3 edge segments, found {}",
                segs.len()
            ),
        });
        return Vec::new();
    }

    const CHAIN_TOL: f64 = 1e-2;
    let mut used = vec![false; segs.len()];
    let mut loop_pts = vec![segs[0].0, segs[0].1];
    used[0] = true;

    for _ in 1..segs.len() {
        let tail = *loop_pts.last().unwrap();
        let mut found = None;
        for (i, &(a, b)) in segs.iter().enumerate() {
            if used[i] {
                continue;
            }
            if pt_dist(tail, a) <= CHAIN_TOL {
                found = Some((i, b));
                break;
            }
            if pt_dist(tail, b) <= CHAIN_TOL {
                found = Some((i, a));
                break;
            }
        }
        let Some((idx, next_pt)) = found else {
            break;
        };
        used[idx] = true;
        loop_pts.push(next_pt);
    }

    let closed = loop_pts.len() >= 4
        && pt_dist(loop_pts[0], *loop_pts.last().unwrap()) <= CHAIN_TOL
        && used.iter().all(|&u| u);

    if !closed {
        defects.push(VisualDefect {
            kind: VisualDefectKind::OpenOrInvalidOutline,
            layer: "board_outline".to_string(),
            location_mm: *loop_pts.last().unwrap_or(&[0.0, 0.0]),
            measured_mm: 0.0,
            detail: "board outline segments do not form a single closed loop".to_string(),
        });
        return Vec::new();
    }

    loop_pts.pop();
    loop_pts
}

fn outline_bounds(
    gko: &IndGerber,
    outline_loop: &[[f64; 2]],
) -> Result<([f64; 2], [f64; 2]), EdaError> {
    let mut min = [f64::INFINITY, f64::INFINITY];
    let mut max = [f64::NEG_INFINITY, f64::NEG_INFINITY];
    if !outline_loop.is_empty() {
        for p in outline_loop {
            min[0] = min[0].min(p[0]);
            min[1] = min[1].min(p[1]);
            max[0] = max[0].max(p[0]);
            max[1] = max[1].max(p[1]);
        }
    } else {
        for d in &gko.draws {
            for p in [d.start, d.end] {
                min[0] = min[0].min(p[0]);
                min[1] = min[1].min(p[1]);
                max[0] = max[0].max(p[0]);
                max[1] = max[1].max(p[1]);
            }
        }
    }
    if !min[0].is_finite() || !max[0].is_finite() {
        return Err(EdaError::GerberFormat {
            line: 1,
            detail: "independent verifier: board outline has no valid coordinates".to_string(),
        });
    }
    Ok((min, max))
}

fn point_inside_board(
    pt: [f64; 2],
    board_min: [f64; 2],
    board_max: [f64; 2],
    outline_poly: Option<&[[f64; 2]]>,
    tol: f64,
) -> bool {
    if pt[0] < board_min[0] - tol
        || pt[0] > board_max[0] + tol
        || pt[1] < board_min[1] - tol
        || pt[1] > board_max[1] + tol
    {
        return false;
    }
    if let Some(poly) = outline_poly {
        pt_in_poly_tol(pt, poly, tol)
    } else {
        true
    }
}

fn check_gerber_outline_containment(
    layer_name: &str,
    layer: &IndGerber,
    board_min: [f64; 2],
    board_max: [f64; 2],
    outline_poly: Option<&[[f64; 2]]>,
    tol: f64,
    defects: &mut Vec<VisualDefect>,
) {
    for (idx, d) in layer.draws.iter().enumerate() {
        if !d.dark {
            continue;
        }
        let r = d.width_mm * 0.5;
        for pt in [
            [d.start[0] - r, d.start[1]],
            [d.start[0] + r, d.start[1]],
            [d.start[0], d.start[1] - r],
            [d.start[0], d.start[1] + r],
            [d.end[0] - r, d.end[1]],
            [d.end[0] + r, d.end[1]],
            [d.end[0], d.end[1] - r],
            [d.end[0], d.end[1] + r],
        ] {
            if !point_inside_board(pt, board_min, board_max, outline_poly, tol) {
                defects.push(VisualDefect {
                    kind: VisualDefectKind::OutsideBoardOutline,
                    layer: layer_name.to_string(),
                    location_mm: pt,
                    measured_mm: 0.0,
                    detail: format!(
                        "{layer_name} draw #{idx} extends outside board outline at ({:.3}, {:.3})",
                        pt[0], pt[1]
                    ),
                });
                break;
            }
        }
    }
    for (idx, f) in layer.flashes.iter().enumerate() {
        if !f.dark {
            continue;
        }
        let (hx, hy) = f.shape.half_extents();
        let samples = [
            [f.center[0] - hx, f.center[1] - hy],
            [f.center[0] + hx, f.center[1] - hy],
            [f.center[0] + hx, f.center[1] + hy],
            [f.center[0] - hx, f.center[1] + hy],
        ];
        if let Some(&bad) = samples
            .iter()
            .find(|&&pt| !point_inside_board(pt, board_min, board_max, outline_poly, tol))
        {
            defects.push(VisualDefect {
                kind: VisualDefectKind::OutsideBoardOutline,
                layer: layer_name.to_string(),
                location_mm: bad,
                measured_mm: 0.0,
                detail: format!(
                    "{layer_name} flash #{idx} at ({:.3}, {:.3}) extends outside board outline",
                    f.center[0], f.center[1]
                ),
            });
        }
    }
    // Geometric region containment tests polygon vertices (exact for convex board outlines);
    // any region edge/interior cutting across a concave outline is caught by the companion
    // raster `outside_outline_pixels` check against `outline_interior_bmp`.
    for (idx, reg) in layer.regions.iter().enumerate() {
        if !reg.dark {
            continue;
        }
        if let Some(&bad) = reg
            .vertices
            .iter()
            .find(|&&pt| !point_inside_board(pt, board_min, board_max, outline_poly, tol))
        {
            defects.push(VisualDefect {
                kind: VisualDefectKind::OutsideBoardOutline,
                layer: layer_name.to_string(),
                location_mm: bad,
                measured_mm: 0.0,
                detail: format!(
                    "{layer_name} region #{idx} vertex ({:.3}, {:.3}) lies outside board outline",
                    bad[0], bad[1]
                ),
            });
        }
    }
}

fn check_drills_outline_containment(
    layer_name: &str,
    drills: &IndExcellon,
    board_min: [f64; 2],
    board_max: [f64; 2],
    outline_poly: Option<&[[f64; 2]]>,
    tol: f64,
    defects: &mut Vec<VisualDefect>,
) {
    for (idx, h) in drills.hits.iter().enumerate() {
        let r = h.diameter_mm * 0.5;
        let samples = [
            [h.x_mm - r, h.y_mm],
            [h.x_mm + r, h.y_mm],
            [h.x_mm, h.y_mm - r],
            [h.x_mm, h.y_mm + r],
        ];
        if let Some(&bad) = samples
            .iter()
            .find(|&&pt| !point_inside_board(pt, board_min, board_max, outline_poly, tol))
        {
            defects.push(VisualDefect {
                kind: VisualDefectKind::OutsideBoardOutline,
                layer: layer_name.to_string(),
                location_mm: bad,
                measured_mm: 0.0,
                detail: format!(
                    "{layer_name} hit #{idx} at ({:.3}, {:.3}) extends outside board outline",
                    h.x_mm, h.y_mm
                ),
            });
        }
    }
}

fn check_pad_to_mask_alignment(
    side_name: &str,
    copper: &IndGerber,
    mask: &IndGerber,
    grid: &RasterGrid,
    mask_bmp: &LayerBitmap,
    max_offset_mm: f64,
    defects: &mut Vec<VisualDefect>,
) -> (usize, usize, f64) {
    let comp_pads: Vec<&IndFlash> = copper
        .flashes
        .iter()
        .filter(|f| f.dark && !f.is_via_pad())
        .collect();
    let mask_flashes: Vec<&IndFlash> = mask.flashes.iter().filter(|f| f.dark).collect();

    let mut matched_mask = vec![false; mask_flashes.len()];
    let mut aligned = 0usize;
    let mut max_measured = 0.0f64;

    for (p_idx, pad) in comp_pads.iter().enumerate() {
        let (hx, hy) = pad.shape.half_extents();
        let search_radius = hx.max(hy) + 0.50;
        let mut best: Option<(usize, f64)> = None;
        for (m_idx, mf) in mask_flashes.iter().enumerate() {
            if matched_mask[m_idx] {
                continue;
            }
            let dist = pt_dist(pad.center, mf.center);
            if dist <= search_radius && best.is_none_or(|(_, bd)| dist < bd) {
                best = Some((m_idx, dist));
            }
        }
        let Some((m_idx, offset)) = best else {
            defects.push(VisualDefect {
                kind: VisualDefectKind::MissingMaskOpening,
                layer: format!("{side_name}_mask"),
                location_mm: pad.center,
                measured_mm: 0.0,
                detail: format!(
                    "{side_name} copper pad #{p_idx} at ({:.3}, {:.3}) has no solder mask opening",
                    pad.center[0], pad.center[1]
                ),
            });
            continue;
        };
        matched_mask[m_idx] = true;
        let mf = mask_flashes[m_idx];
        max_measured = max_measured.max(offset);

        let mut pad_ok = true;
        if offset > max_offset_mm + 1e-6 {
            pad_ok = false;
            defects.push(VisualDefect {
                kind: VisualDefectKind::MaskMisalignment,
                layer: format!("{side_name}_mask"),
                location_mm: pad.center,
                measured_mm: offset,
                detail: format!(
                    "{side_name} pad #{p_idx} at ({:.3}, {:.3}) mask offset {offset:.4} mm > {:.4} mm",
                    pad.center[0], pad.center[1], max_offset_mm
                ),
            });
        }
        if !mf.shape.covers(pad.shape, 1e-4) {
            pad_ok = false;
            defects.push(VisualDefect {
                kind: VisualDefectKind::MaskUndersized,
                layer: format!("{side_name}_mask"),
                location_mm: pad.center,
                measured_mm: mf.shape.min_dim(),
                detail: format!(
                    "{side_name} mask opening for pad #{p_idx} at ({:.3}, {:.3}) does not cover pad shape",
                    pad.center[0], pad.center[1]
                ),
            });
        }
        // Raster-level verification: confirm every pixel inside this pad's pixel AABB is
        // covered by the mask bitmap without allocating or scanning the full canvas.
        if pad_ok {
            let uncovered = count_uncovered_pad_pixels(pad.center, pad.shape, grid, mask_bmp);
            if uncovered > 0 {
                pad_ok = false;
                defects.push(VisualDefect {
                    kind: VisualDefectKind::MaskUndersized,
                    layer: format!("{side_name}_mask"),
                    location_mm: pad.center,
                    measured_mm: uncovered as f64,
                    detail: format!(
                        "{side_name} pad #{p_idx} has {uncovered} raster pixel(s) uncovered by mask"
                    ),
                });
            }
        }
        if pad_ok {
            aligned += 1;
        }
    }

    // Any remaining mask opening must correspond to an untented ViaPad on copper.
    for (m_idx, mf) in mask_flashes.iter().enumerate() {
        if matched_mask[m_idx] {
            continue;
        }
        let matches_via = copper.flashes.iter().any(|cf| {
            cf.dark
                && cf.is_via_pad()
                && pt_dist(cf.center, mf.center) <= max_offset_mm + 1e-6
                && mf.shape.covers(cf.shape, 1e-4)
        });
        if !matches_via {
            defects.push(VisualDefect {
                kind: VisualDefectKind::OrphanMaskOpening,
                layer: format!("{side_name}_mask"),
                location_mm: mf.center,
                measured_mm: 0.0,
                detail: format!(
                    "{side_name} mask opening #{m_idx} at ({:.3}, {:.3}) has no matching copper pad/via",
                    mf.center[0], mf.center[1]
                ),
            });
        }
    }

    (comp_pads.len(), aligned, max_measured)
}

fn check_pth_drill_concentricity(
    pth: &IndExcellon,
    top_copper: &IndGerber,
    bot_copper: &IndGerber,
    max_drill_offset_mm: f64,
    defects: &mut Vec<VisualDefect>,
) -> (usize, f64) {
    let mut aligned = 0usize;
    let mut max_measured = 0.0f64;

    for (h_idx, hit) in pth.hits.iter().enumerate() {
        let hit_pt = [hit.x_mm, hit.y_mm];
        let mut hit_ok = true;
        for (layer_name, layer) in [("top_copper", top_copper), ("bottom_copper", bot_copper)] {
            let best = layer
                .flashes
                .iter()
                .filter(|f| f.dark)
                .map(|f| (f, pt_dist(hit_pt, f.center)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((pad, offset)) = best else {
                hit_ok = false;
                defects.push(VisualDefect {
                    kind: VisualDefectKind::DrillMisalignment,
                    layer: layer_name.to_string(),
                    location_mm: hit_pt,
                    measured_mm: f64::INFINITY,
                    detail: format!(
                        "PTH drill #{h_idx} at ({:.3}, {:.3}) has no copper pad on {layer_name}",
                        hit.x_mm, hit.y_mm
                    ),
                });
                continue;
            };
            max_measured = max_measured.max(offset);
            if offset > max_drill_offset_mm + 1e-6 {
                hit_ok = false;
                defects.push(VisualDefect {
                    kind: VisualDefectKind::DrillMisalignment,
                    layer: layer_name.to_string(),
                    location_mm: hit_pt,
                    measured_mm: offset,
                    detail: format!(
                        "PTH drill #{h_idx} at ({:.3}, {:.3}) offset {offset:.4} mm > {:.4} mm from {layer_name} pad at ({:.3}, {:.3})",
                        hit.x_mm, hit.y_mm, max_drill_offset_mm, pad.center[0], pad.center[1]
                    ),
                });
            } else {
                let ring = (pad.shape.min_dim() - hit.diameter_mm) * 0.5 - offset;
                if ring < -1e-5 {
                    hit_ok = false;
                    defects.push(VisualDefect {
                        kind: VisualDefectKind::DrillBreakout,
                        layer: layer_name.to_string(),
                        location_mm: hit_pt,
                        measured_mm: ring,
                        detail: format!(
                            "PTH drill #{h_idx} (d={:.3} mm) breaks out of {layer_name} pad (ring={ring:.4} mm)",
                            hit.diameter_mm
                        ),
                    });
                }
            }
        }
        if hit_ok {
            aligned += 1;
        }
    }
    (aligned, max_measured)
}

fn check_npth_no_copper_overlap(
    npth: &IndExcellon,
    top_copper: &IndGerber,
    bot_copper: &IndGerber,
    npth_bmp: &LayerBitmap,
    top_bmp: &LayerBitmap,
    bot_bmp: &LayerBitmap,
    defects: &mut Vec<VisualDefect>,
) {
    for (layer_name, copper, copper_bmp) in [
        ("top_copper", top_copper, top_bmp),
        ("bottom_copper", bot_copper, bot_bmp),
    ] {
        let mut reported = false;
        for (h_idx, hit) in npth.hits.iter().enumerate() {
            let r = hit.diameter_mm * 0.5;
            let c = [hit.x_mm, hit.y_mm];
            let hits_draw = copper
                .draws
                .iter()
                .filter(|d| d.dark)
                .any(|d| pt_seg_dist(c, d.start, d.end) < r + d.width_mm * 0.5 - 1e-6);
            let hits_flash = copper
                .flashes
                .iter()
                .filter(|f| f.dark)
                .any(|f| disk_shape_distance(c, r, f.center, f.shape) < -1e-6);
            let hits_region = copper
                .regions
                .iter()
                .filter(|reg| reg.dark)
                .any(|reg| disk_intersects_polygon(c, r, &reg.vertices));
            if hits_draw || hits_flash || hits_region {
                reported = true;
                defects.push(VisualDefect {
                    kind: VisualDefectKind::NpthCopperOverlap,
                    layer: layer_name.to_string(),
                    location_mm: c,
                    measured_mm: 0.0,
                    detail: format!(
                        "NPTH mounting hole #{h_idx} at ({:.3}, {:.3}) overlaps copper on {layer_name}",
                        hit.x_mm, hit.y_mm
                    ),
                });
            }
        }
        let overlap_px = npth_bmp.overlap_pixels(copper_bmp);
        if overlap_px > 0 && !reported {
            defects.push(VisualDefect {
                kind: VisualDefectKind::NpthCopperOverlap,
                layer: layer_name.to_string(),
                location_mm: [0.0, 0.0],
                measured_mm: overlap_px as f64,
                detail: format!(
                    "NPTH drill bitmap overlaps {layer_name} copper by {overlap_px} pixel(s)"
                ),
            });
        }
    }
}

fn count_silk_over_pad_or_mask_pixels(
    silk: &LayerBitmap,
    pads: &LayerBitmap,
    mask: &LayerBitmap,
) -> usize {
    silk.pixels
        .iter()
        .enumerate()
        .filter(|&(i, &s)| s != 0 && (pads.pixels[i] != 0 || mask.pixels[i] != 0))
        .count()
}

#[allow(clippy::too_many_arguments)]
fn check_silk_over_pad_geometry(
    layer_name: &str,
    silk: &IndGerber,
    copper: &IndGerber,
    mask: &IndGerber,
    pth: &IndExcellon,
    npth: &IndExcellon,
    overlap_pixels: usize,
    defects: &mut Vec<VisualDefect>,
) {
    let mut forbidden: Vec<([f64; 2], IndShape)> = Vec::new();
    for f in &copper.flashes {
        if f.dark && !f.is_via_pad() {
            forbidden.push((f.center, f.shape));
        }
    }
    for f in &mask.flashes {
        if f.dark {
            forbidden.push((f.center, f.shape));
        }
    }
    for h in pth.hits.iter().chain(npth.hits.iter()) {
        forbidden.push(([h.x_mm, h.y_mm], IndShape::Circle(h.diameter_mm)));
    }

    let mut geo_violations = 0usize;
    for (idx, d) in silk.draws.iter().enumerate() {
        if !d.dark {
            continue;
        }
        let sr = d.width_mm * 0.5;
        if let Some(&(fc, _)) = forbidden
            .iter()
            .find(|&&(fc, fs)| capsule_shape_distance(d.start, d.end, sr, fc, fs) <= 0.0)
        {
            geo_violations += 1;
            defects.push(VisualDefect {
                kind: VisualDefectKind::SilkOverPad,
                layer: layer_name.to_string(),
                location_mm: fc,
                measured_mm: 0.0,
                detail: format!(
                    "{layer_name} stroke #{idx} overlaps pad/mask/drill near ({:.3}, {:.3})",
                    fc[0], fc[1]
                ),
            });
        }
    }
    for (idx, sf) in silk.flashes.iter().enumerate() {
        if !sf.dark {
            continue;
        }
        let (hx, hy) = sf.shape.half_extents();
        let r = hx.max(hy);
        if let Some(&(fc, _)) = forbidden
            .iter()
            .find(|&&(fc, fs)| disk_shape_distance(sf.center, r, fc, fs) <= 0.0)
        {
            geo_violations += 1;
            defects.push(VisualDefect {
                kind: VisualDefectKind::SilkOverPad,
                layer: layer_name.to_string(),
                location_mm: fc,
                measured_mm: 0.0,
                detail: format!(
                    "{layer_name} flash #{idx} overlaps pad/mask/drill near ({:.3}, {:.3})",
                    fc[0], fc[1]
                ),
            });
        }
    }

    if overlap_pixels > 0 && geo_violations == 0 {
        defects.push(VisualDefect {
            kind: VisualDefectKind::SilkOverPad,
            layer: layer_name.to_string(),
            location_mm: [0.0, 0.0],
            measured_mm: overlap_pixels as f64,
            detail: format!(
                "{layer_name} has {overlap_pixels} raster pixel(s) overlapping pad/mask"
            ),
        });
    }
}

fn disk_shape_distance(c: [f64; 2], r: f64, fc: [f64; 2], fs: IndShape) -> f64 {
    match fs {
        IndShape::Circle(d) => pt_dist(c, fc) - r - d * 0.5,
        IndShape::Rect(w, h) => {
            let min = [fc[0] - w * 0.5, fc[1] - h * 0.5];
            let max = [fc[0] + w * 0.5, fc[1] + h * 0.5];
            pt_aabb_dist(c, min, max) - r
        }
        IndShape::Oblong(w, h) => {
            if (w - h).abs() <= 1e-12 {
                pt_dist(c, fc) - r - w * 0.5
            } else if w > h {
                let half = (w - h) * 0.5;
                pt_seg_dist(c, [fc[0] - half, fc[1]], [fc[0] + half, fc[1]]) - r - h * 0.5
            } else {
                let half = (h - w) * 0.5;
                pt_seg_dist(c, [fc[0], fc[1] - half], [fc[0], fc[1] + half]) - r - w * 0.5
            }
        }
    }
}

fn capsule_shape_distance(a: [f64; 2], b: [f64; 2], r: f64, fc: [f64; 2], fs: IndShape) -> f64 {
    match fs {
        IndShape::Circle(d) => pt_seg_dist(fc, a, b) - r - d * 0.5,
        IndShape::Rect(w, h) => {
            let min = [fc[0] - w * 0.5, fc[1] - h * 0.5];
            let max = [fc[0] + w * 0.5, fc[1] + h * 0.5];
            seg_aabb_dist(a, b, min, max) - r
        }
        IndShape::Oblong(w, h) => {
            if (w - h).abs() <= 1e-12 {
                pt_seg_dist(fc, a, b) - r - w * 0.5
            } else if w > h {
                let half = (w - h) * 0.5;
                seg_seg_dist(a, b, [fc[0] - half, fc[1]], [fc[0] + half, fc[1]]) - r - h * 0.5
            } else {
                let half = (h - w) * 0.5;
                seg_seg_dist(a, b, [fc[0], fc[1] - half], [fc[0], fc[1] + half]) - r - w * 0.5
            }
        }
    }
}

fn disk_intersects_polygon(c: [f64; 2], r: f64, poly: &[[f64; 2]]) -> bool {
    if pt_in_poly_tol(c, poly, 1e-6) {
        return true;
    }
    let n = poly.len();
    for i in 0..n {
        if pt_seg_dist(c, poly[i], poly[(i + 1) % n]) < r - 1e-6 {
            return true;
        }
    }
    false
}

fn pt_aabb_dist(p: [f64; 2], min: [f64; 2], max: [f64; 2]) -> f64 {
    let dx = if p[0] < min[0] {
        min[0] - p[0]
    } else if p[0] > max[0] {
        p[0] - max[0]
    } else {
        0.0
    };
    let dy = if p[1] < min[1] {
        min[1] - p[1]
    } else if p[1] > max[1] {
        p[1] - max[1]
    } else {
        0.0
    };
    dx.hypot(dy)
}

fn seg_intersects_aabb_ind(a: [f64; 2], b: [f64; 2], min: [f64; 2], max: [f64; 2]) -> bool {
    let mut t0 = 0.0f64;
    let mut t1 = 1.0f64;
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    for (p, q) in [
        (-dx, a[0] - min[0]),
        (dx, max[0] - a[0]),
        (-dy, a[1] - min[1]),
        (dy, max[1] - a[1]),
    ] {
        if p.abs() <= 1e-15 {
            if q < -1e-12 {
                return false;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return false;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return false;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    t0 <= t1 + 1e-12
}

fn seg_aabb_dist(a: [f64; 2], b: [f64; 2], min: [f64; 2], max: [f64; 2]) -> f64 {
    if seg_intersects_aabb_ind(a, b, min, max) {
        return 0.0;
    }
    let c0 = [min[0], min[1]];
    let c1 = [max[0], min[1]];
    let c2 = [max[0], max[1]];
    let c3 = [min[0], max[1]];
    pt_aabb_dist(a, min, max)
        .min(pt_aabb_dist(b, min, max))
        .min(pt_seg_dist(c0, a, b))
        .min(pt_seg_dist(c1, a, b))
        .min(pt_seg_dist(c2, a, b))
        .min(pt_seg_dist(c3, a, b))
}

fn orient_ind(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn on_seg_bbox(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> bool {
    p[0] >= a[0].min(b[0]) - 1e-12
        && p[0] <= a[0].max(b[0]) + 1e-12
        && p[1] >= a[1].min(b[1]) - 1e-12
        && p[1] <= a[1].max(b[1]) + 1e-12
}

fn segs_intersect_ind(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> bool {
    let o1 = orient_ind(a1, a2, b1);
    let o2 = orient_ind(a1, a2, b2);
    let o3 = orient_ind(b1, b2, a1);
    let o4 = orient_ind(b1, b2, a2);
    if ((o1 > 1e-12 && o2 < -1e-12) || (o1 < -1e-12 && o2 > 1e-12))
        && ((o3 > 1e-12 && o4 < -1e-12) || (o3 < -1e-12 && o4 > 1e-12))
    {
        return true;
    }
    (o1.abs() <= 1e-12 && on_seg_bbox(b1, a1, a2))
        || (o2.abs() <= 1e-12 && on_seg_bbox(b2, a1, a2))
        || (o3.abs() <= 1e-12 && on_seg_bbox(a1, b1, b2))
        || (o4.abs() <= 1e-12 && on_seg_bbox(a2, b1, b2))
}

fn seg_seg_dist(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> f64 {
    if segs_intersect_ind(a1, a2, b1, b2) {
        return 0.0;
    }
    pt_seg_dist(a1, b1, b2)
        .min(pt_seg_dist(a2, b1, b2))
        .min(pt_seg_dist(b1, a1, a2))
        .min(pt_seg_dist(b2, a1, a2))
}
