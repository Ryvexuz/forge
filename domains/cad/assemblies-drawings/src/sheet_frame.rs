use std::collections::BTreeSet;

use crate::bom::BillOfMaterials;
use crate::drawing::{
    Dimension2D, DrawingSheet, DrawingText2D, OrthographicView, ProjectedArc2D, ProjectedCircle2D,
    ProjectedEdge2D,
};
use crate::dxf::{
    DxfEntity, RoundTripReport, sheet_to_entities, validate_dxf_entity, verify_entities_round_trip,
    write_dxf_r12_entities,
};
use crate::error::AsmError;
use crate::math::{Vec2, check_finite_f64};

/// Standard ISO 216 landscape drawing sheet formats or a custom sheet size in millimetres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SheetStandard {
    IsoA4Landscape,
    IsoA3Landscape,
    IsoA2Landscape,
    IsoA1Landscape,
    Custom { width_mm: f64, height_mm: f64 },
}

impl SheetStandard {
    /// Returns the sheet dimensions `[width_mm, height_mm]`.
    pub fn size_mm(&self) -> Result<Vec2, AsmError> {
        match *self {
            Self::IsoA4Landscape => Ok([297.0, 210.0]),
            Self::IsoA3Landscape => Ok([420.0, 297.0]),
            Self::IsoA2Landscape => Ok([594.0, 420.0]),
            Self::IsoA1Landscape => Ok([841.0, 594.0]),
            Self::Custom {
                width_mm,
                height_mm,
            } => {
                let w = check_finite_f64(width_mm, "SheetStandard::Custom.width_mm")?;
                let h = check_finite_f64(height_mm, "SheetStandard::Custom.height_mm")?;
                if w <= 0.0 || h <= 0.0 {
                    return Err(AsmError::InvalidInput {
                        context: "SheetStandard::size_mm".to_string(),
                        detail: format!("custom sheet dimensions must be > 0, got {w} x {h} mm"),
                    });
                }
                Ok([w, h])
            }
        }
    }
}

/// ISO 128-30 orthographic projection convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectionStandard {
    ThirdAngle,
    FirstAngle,
}

/// Title block metadata fields placed in the ISO bottom-right title block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TitleBlockMetadata {
    pub drawing_title: String,
    pub drawing_number: String,
    pub revision: String,
    pub author: String,
    pub date: String,
    pub material: String,
    pub scale_label: String,
    pub units: String,
    pub projection: ProjectionStandard,
    pub sheet_index: u32,
    pub sheet_total: u32,
}

impl TitleBlockMetadata {
    /// Validates all string and pagination fields for DXF-safe single-line rendering.
    pub fn validate(&self) -> Result<(), AsmError> {
        let fields = [
            ("drawing_title", self.drawing_title.as_str()),
            ("drawing_number", self.drawing_number.as_str()),
            ("revision", self.revision.as_str()),
            ("author", self.author.as_str()),
            ("date", self.date.as_str()),
            ("material", self.material.as_str()),
            ("scale_label", self.scale_label.as_str()),
            ("units", self.units.as_str()),
        ];
        for (name, value) in fields {
            if value.contains('\n') || value.contains('\r') || value.contains('\0') {
                return Err(AsmError::InvalidInput {
                    context: format!("TitleBlockMetadata.{name}"),
                    detail: "title block fields must not contain line breaks or NUL bytes"
                        .to_string(),
                });
            }
        }
        if self.drawing_title.trim().is_empty() {
            return Err(AsmError::InvalidInput {
                context: "TitleBlockMetadata.drawing_title".to_string(),
                detail: "drawing_title must not be empty".to_string(),
            });
        }
        if self.drawing_number.trim().is_empty() {
            return Err(AsmError::InvalidInput {
                context: "TitleBlockMetadata.drawing_number".to_string(),
                detail: "drawing_number must not be empty".to_string(),
            });
        }
        if self.sheet_index == 0 || self.sheet_index > self.sheet_total {
            return Err(AsmError::InvalidInput {
                context: "TitleBlockMetadata.sheet_index".to_string(),
                detail: format!(
                    "sheet_index ({}) must be in 1..=sheet_total ({})",
                    self.sheet_index, self.sheet_total
                ),
            });
        }
        Ok(())
    }
}

/// Configuration options for composing a framed engineering drawing sheet.
#[derive(Debug, Clone, PartialEq)]
pub struct SheetFrameOptions {
    pub standard: SheetStandard,
    pub margin_mm: f64,
    pub title_block_width_mm: f64,
    pub title_block_height_mm: f64,
    pub bom_row_height_mm: f64,
    pub include_bom_table: bool,
    pub include_projection_symbol: bool,
    pub auto_scale_views: bool,
}

impl Default for SheetFrameOptions {
    fn default() -> Self {
        Self {
            standard: SheetStandard::IsoA3Landscape,
            margin_mm: 10.0,
            title_block_width_mm: 140.0,
            title_block_height_mm: 42.0,
            bom_row_height_mm: 6.0,
            include_bom_table: true,
            include_projection_symbol: true,
            auto_scale_views: true,
        }
    }
}

/// A composed drawing sheet with border, title block, optional BOM table, and scaled/placed views.
#[derive(Debug, Clone, PartialEq)]
pub struct FramedDrawingSheet {
    pub sheet: DrawingSheet,
    pub standard: SheetStandard,
    pub sheet_size_mm: Vec2,
    pub view_scale: f64,
    pub title_block: TitleBlockMetadata,
    pub bom: Option<BillOfMaterials>,
    pub frame_entities: Vec<DxfEntity>,
}

#[derive(Debug, Clone, Copy)]
struct Rect2D {
    min: Vec2,
    max: Vec2,
}

impl Rect2D {
    fn width(self) -> f64 {
        self.max[0] - self.min[0]
    }

    fn height(self) -> f64 {
        self.max[1] - self.min[1]
    }

    fn area(self) -> f64 {
        self.width().max(0.0) * self.height().max(0.0)
    }

    fn inset(self, pad_x: f64, pad_y: f64) -> Option<Self> {
        let min = [self.min[0] + pad_x, self.min[1] + pad_y];
        let max = [self.max[0] - pad_x, self.max[1] - pad_y];
        if max[0] - min[0] > 1e-3 && max[1] - min[1] > 1e-3 {
            Some(Self { min, max })
        } else {
            None
        }
    }
}

fn update_bounds_point(bmin: &mut Vec2, bmax: &mut Vec2, p: Vec2) {
    bmin[0] = bmin[0].min(p[0]);
    bmin[1] = bmin[1].min(p[1]);
    bmax[0] = bmax[0].max(p[0]);
    bmax[1] = bmax[1].max(p[1]);
}

fn angle_in_ccw_arc(angle_deg: f64, start_deg: f64, end_deg: f64) -> bool {
    let norm = |a: f64| {
        let mut x = a % 360.0;
        if x < 0.0 {
            x += 360.0;
        }
        x
    };
    let s = norm(start_deg);
    let e = norm(end_deg);
    let a = norm(angle_deg);
    let sweep = if e > s { e - s } else { 360.0 - (s - e) };
    let rel = if a >= s { a - s } else { 360.0 - (s - a) };
    rel <= sweep + 1e-9
}

fn update_bounds_arc(bmin: &mut Vec2, bmax: &mut Vec2, arc: &ProjectedArc2D) {
    let s_rad = arc.start_angle_deg.to_radians();
    let e_rad = arc.end_angle_deg.to_radians();
    update_bounds_point(
        bmin,
        bmax,
        [
            arc.center[0] + arc.radius * s_rad.cos(),
            arc.center[1] + arc.radius * s_rad.sin(),
        ],
    );
    update_bounds_point(
        bmin,
        bmax,
        [
            arc.center[0] + arc.radius * e_rad.cos(),
            arc.center[1] + arc.radius * e_rad.sin(),
        ],
    );
    for (deg, dir) in [
        (0.0, [1.0, 0.0]),
        (90.0, [0.0, 1.0]),
        (180.0, [-1.0, 0.0]),
        (270.0, [0.0, -1.0]),
    ] {
        if angle_in_ccw_arc(deg, arc.start_angle_deg, arc.end_angle_deg) {
            update_bounds_point(
                bmin,
                bmax,
                [
                    arc.center[0] + arc.radius * dir[0],
                    arc.center[1] + arc.radius * dir[1],
                ],
            );
        }
    }
}

fn compute_view_bounds(
    edges: &[ProjectedEdge2D],
    circles: &[ProjectedCircle2D],
    arcs: &[ProjectedArc2D],
    dimensions: &[Dimension2D],
    labels: &[DrawingText2D],
) -> (Vec2, Vec2) {
    let mut bmin = [f64::INFINITY, f64::INFINITY];
    let mut bmax = [f64::NEG_INFINITY, f64::NEG_INFINITY];

    for e in edges {
        update_bounds_point(&mut bmin, &mut bmax, e.start);
        update_bounds_point(&mut bmin, &mut bmax, e.end);
    }
    for c in circles {
        update_bounds_point(
            &mut bmin,
            &mut bmax,
            [c.center[0] - c.radius, c.center[1] - c.radius],
        );
        update_bounds_point(
            &mut bmin,
            &mut bmax,
            [c.center[0] + c.radius, c.center[1] + c.radius],
        );
    }
    for a in arcs {
        update_bounds_arc(&mut bmin, &mut bmax, a);
    }
    for d in dimensions {
        match d {
            Dimension2D::Linear {
                p1,
                p2,
                dim_line_pos,
                ..
            } => {
                update_bounds_point(&mut bmin, &mut bmax, *p1);
                update_bounds_point(&mut bmin, &mut bmax, *p2);
                update_bounds_point(&mut bmin, &mut bmax, *dim_line_pos);
            }
            Dimension2D::Diameter {
                center,
                radius_mm,
                leader_pos,
                ..
            } => {
                update_bounds_point(
                    &mut bmin,
                    &mut bmax,
                    [center[0] - radius_mm, center[1] - radius_mm],
                );
                update_bounds_point(
                    &mut bmin,
                    &mut bmax,
                    [center[0] + radius_mm, center[1] + radius_mm],
                );
                update_bounds_point(&mut bmin, &mut bmax, *leader_pos);
            }
        }
    }
    for lbl in labels {
        update_bounds_point(&mut bmin, &mut bmax, lbl.position);
        update_bounds_point(
            &mut bmin,
            &mut bmax,
            [
                lbl.position[0] + (lbl.content.len() as f64) * lbl.height_mm * 0.6,
                lbl.position[1] + lbl.height_mm,
            ],
        );
    }
    if !bmin[0].is_finite() {
        bmin = [0.0, 0.0];
        bmax = [0.0, 0.0];
    }
    (bmin, bmax)
}

fn compute_sheet_entity_bounds(sheet: &DrawingSheet) -> (Vec2, Vec2) {
    let mut smin = [f64::INFINITY, f64::INFINITY];
    let mut smax = [f64::NEG_INFINITY, f64::NEG_INFINITY];
    for view in &sheet.views {
        let (vmin, vmax) = compute_view_bounds(
            &view.edges,
            &view.circles,
            &view.arcs,
            &view.dimensions,
            &view.labels,
        );
        update_bounds_point(&mut smin, &mut smax, vmin);
        update_bounds_point(&mut smin, &mut smax, vmax);
    }
    if !smin[0].is_finite() {
        ([0.0, 0.0], [0.0, 0.0])
    } else {
        (smin, smax)
    }
}

fn transform_point_2d(p: Vec2, scale: f64, tx: f64, ty: f64) -> Vec2 {
    [tx + scale * p[0], ty + scale * p[1]]
}

fn transform_view(view: &OrthographicView, scale: f64, tx: f64, ty: f64) -> OrthographicView {
    let edges: Vec<ProjectedEdge2D> = view
        .edges
        .iter()
        .map(|e| ProjectedEdge2D {
            start: transform_point_2d(e.start, scale, tx, ty),
            end: transform_point_2d(e.end, scale, tx, ty),
            visibility: e.visibility,
            part_id: e.part_id,
        })
        .collect();
    let circles: Vec<ProjectedCircle2D> = view
        .circles
        .iter()
        .map(|c| ProjectedCircle2D {
            center: transform_point_2d(c.center, scale, tx, ty),
            radius: c.radius * scale,
            visibility: c.visibility,
            part_id: c.part_id,
        })
        .collect();
    let arcs: Vec<ProjectedArc2D> = view
        .arcs
        .iter()
        .map(|a| ProjectedArc2D {
            center: transform_point_2d(a.center, scale, tx, ty),
            radius: a.radius * scale,
            start_angle_deg: a.start_angle_deg,
            end_angle_deg: a.end_angle_deg,
            visibility: a.visibility,
            part_id: a.part_id,
        })
        .collect();
    let dimensions: Vec<Dimension2D> = view
        .dimensions
        .iter()
        .map(|d| match d {
            Dimension2D::Linear {
                p1,
                p2,
                dim_line_pos,
                value_mm,
                label,
            } => Dimension2D::Linear {
                p1: transform_point_2d(*p1, scale, tx, ty),
                p2: transform_point_2d(*p2, scale, tx, ty),
                dim_line_pos: transform_point_2d(*dim_line_pos, scale, tx, ty),
                value_mm: *value_mm,
                label: label.clone(),
            },
            Dimension2D::Diameter {
                center,
                radius_mm,
                leader_pos,
                value_mm,
                label,
            } => Dimension2D::Diameter {
                center: transform_point_2d(*center, scale, tx, ty),
                radius_mm: radius_mm * scale,
                leader_pos: transform_point_2d(*leader_pos, scale, tx, ty),
                value_mm: *value_mm,
                label: label.clone(),
            },
        })
        .collect();
    let labels: Vec<DrawingText2D> = view
        .labels
        .iter()
        .map(|l| DrawingText2D {
            position: transform_point_2d(l.position, scale, tx, ty),
            height_mm: l.height_mm * scale,
            content: l.content.clone(),
            layer: l.layer.clone(),
        })
        .collect();

    let (bounds_min, bounds_max) =
        compute_view_bounds(&edges, &circles, &arcs, &dimensions, &labels);

    OrthographicView {
        kind: view.kind,
        offset_mm: transform_point_2d(view.offset_mm, scale, tx, ty),
        bounds_min,
        bounds_max,
        edges,
        circles,
        arcs,
        dimensions,
        labels,
    }
}

fn push_line(
    out: &mut Vec<DxfEntity>,
    layer: &str,
    linetype: &str,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
) {
    out.push(DxfEntity::Line {
        layer: layer.to_string(),
        linetype: linetype.to_string(),
        x1,
        y1,
        x2,
        y2,
    });
}

fn push_rect(out: &mut Vec<DxfEntity>, layer: &str, min: Vec2, max: Vec2) {
    push_line(out, layer, "CONTINUOUS", min[0], min[1], max[0], min[1]);
    push_line(out, layer, "CONTINUOUS", max[0], min[1], max[0], max[1]);
    push_line(out, layer, "CONTINUOUS", max[0], max[1], min[0], max[1]);
    push_line(out, layer, "CONTINUOUS", min[0], max[1], min[0], min[1]);
}

fn push_text(out: &mut Vec<DxfEntity>, layer: &str, x: f64, y: f64, height: f64, text: String) {
    out.push(DxfEntity::Text {
        layer: layer.to_string(),
        x,
        y,
        height,
        text,
    });
}

fn sanitize_single_line(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\0') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn push_cell_label_value(
    out: &mut Vec<DxfEntity>,
    layer: &str,
    cell: Rect2D,
    label: &str,
    value: &str,
) {
    let x0 = cell.min[0];
    let y0 = cell.min[1];
    let y1 = cell.max[1];
    let cw = cell.width();
    let ch = cell.height();
    let pad_x = (cw * 0.04).clamp(0.2, 1.5);
    let pad_y = (ch * 0.10).clamp(0.15, 1.2);
    let label_h = (ch * 0.22).clamp(0.8, 2.2);
    let value_h = (ch * 0.34).clamp(1.0, 3.5);

    let label_y = (y1 - pad_y - label_h).max(y0 + pad_y);
    push_text(out, layer, x0 + pad_x, label_y, label_h, label.to_string());

    if !value.is_empty() {
        push_text(
            out,
            layer,
            x0 + pad_x,
            y0 + pad_y,
            value_h,
            value.to_string(),
        );
    }
}

fn emit_projection_symbol(
    out: &mut Vec<DxfEntity>,
    projection: ProjectionStandard,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
) {
    let cw = x1 - x0;
    let ch = y1 - y0;
    let pad_x = (cw * 0.04).clamp(0.2, 1.5);
    let pad_y = (ch * 0.08).clamp(0.15, 1.0);
    let label_h = (ch * 0.12).clamp(0.8, 2.0);
    let label_y = (y1 - pad_y - label_h).max(y0 + pad_y);
    let label = match projection {
        ProjectionStandard::FirstAngle => "1ST ANGLE",
        ProjectionStandard::ThirdAngle => "3RD ANGLE",
    };
    push_text(
        out,
        "TITLEBLOCK",
        x0 + pad_x,
        label_y,
        label_h,
        label.to_string(),
    );

    // Lower symbol region below label
    let sym_y1 = (label_y - pad_y * 0.5).max(y0 + ch * 0.5);
    let sw = x1 - x0;
    let sh = sym_y1 - y0;
    let cy = 0.5 * (y0 + sym_y1);
    let cx_mid = 0.5 * (x0 + x1);

    // Total symbol span: width = 5.4 * R (with centerline overhangs), height = 2.6 * R
    let big_r = (sw * 0.82 / 5.4).min(sh * 0.82 / 2.6);
    let small_r = 0.5 * big_r;

    let (cx_circ, x_small, x_large) = match projection {
        // ISO 128-30 First Angle: trapezoid on LEFT with large end facing circles on RIGHT.
        ProjectionStandard::FirstAngle => (
            cx_mid + 1.4 * big_r,
            cx_mid - 2.4 * big_r,
            cx_mid - 0.4 * big_r,
        ),
        // ISO 128-30 Third Angle: concentric circles on LEFT, trapezoid on RIGHT with small end facing circles.
        ProjectionStandard::ThirdAngle => (
            cx_mid - 1.4 * big_r,
            cx_mid + 0.4 * big_r,
            cx_mid + 2.4 * big_r,
        ),
    };

    // Concentric circles
    out.push(DxfEntity::Circle {
        layer: "TITLEBLOCK".to_string(),
        linetype: "CONTINUOUS".to_string(),
        cx: cx_circ,
        cy,
        radius: big_r,
    });
    out.push(DxfEntity::Circle {
        layer: "TITLEBLOCK".to_string(),
        linetype: "CONTINUOUS".to_string(),
        cx: cx_circ,
        cy,
        radius: small_r,
    });

    // Truncated cone trapezoid (4 edges)
    push_line(
        out,
        "TITLEBLOCK",
        "CONTINUOUS",
        x_small,
        cy - small_r,
        x_large,
        cy - big_r,
    );
    push_line(
        out,
        "TITLEBLOCK",
        "CONTINUOUS",
        x_large,
        cy - big_r,
        x_large,
        cy + big_r,
    );
    push_line(
        out,
        "TITLEBLOCK",
        "CONTINUOUS",
        x_large,
        cy + big_r,
        x_small,
        cy + small_r,
    );
    push_line(
        out,
        "TITLEBLOCK",
        "CONTINUOUS",
        x_small,
        cy + small_r,
        x_small,
        cy - small_r,
    );

    // Centerlines (dashed)
    push_line(
        out,
        "TITLEBLOCK",
        "DASHED",
        cx_mid - 2.7 * big_r,
        cy,
        cx_mid + 2.7 * big_r,
        cy,
    );
    push_line(
        out,
        "TITLEBLOCK",
        "DASHED",
        cx_circ,
        cy - 1.3 * big_r,
        cx_circ,
        cy + 1.3 * big_r,
    );
}

fn emit_title_block(
    out: &mut Vec<DxfEntity>,
    tb_rect: Rect2D,
    meta: &TitleBlockMetadata,
    view_scale: f64,
    include_projection_symbol: bool,
) {
    let x0 = tb_rect.min[0];
    let y0 = tb_rect.min[1];
    let x1 = tb_rect.max[0];
    let y1 = tb_rect.max[1];
    let w = x1 - x0;
    let h = y1 - y0;

    let y_r1 = y0 + 0.22 * h;
    let y_r2 = y0 + 0.44 * h;
    let y_r3 = y0 + 0.70 * h;

    let x_c1 = x0 + 0.34 * w;
    let x_c2 = x0 + 0.60 * w;
    let x_c3 = x0 + 0.80 * w;
    let x_proj = if include_projection_symbol {
        x0 + 0.72 * w
    } else {
        x1
    };

    // Outer title block frame
    push_rect(out, "TITLEBLOCK", tb_rect.min, tb_rect.max);

    // Horizontal cell dividers
    push_line(out, "TITLEBLOCK", "CONTINUOUS", x0, y_r1, x1, y_r1);
    push_line(out, "TITLEBLOCK", "CONTINUOUS", x0, y_r2, x1, y_r2);
    push_line(out, "TITLEBLOCK", "CONTINUOUS", x0, y_r3, x_proj, y_r3);

    // Vertical cell dividers
    push_line(out, "TITLEBLOCK", "CONTINUOUS", x_c1, y0, x_c1, y_r2);
    push_line(out, "TITLEBLOCK", "CONTINUOUS", x_c2, y0, x_c2, y_r2);
    push_line(out, "TITLEBLOCK", "CONTINUOUS", x_c3, y0, x_c3, y_r1);
    if include_projection_symbol {
        push_line(out, "TITLEBLOCK", "CONTINUOUS", x_proj, y_r2, x_proj, y1);
    }

    let scale_display = if meta.scale_label.trim().is_empty() {
        if (view_scale - 1.0).abs() <= 1e-6 {
            "1:1".to_string()
        } else if view_scale < 1.0 {
            format!("1:{:.2}", 1.0 / view_scale)
        } else {
            format!("{view_scale:.2}:1")
        }
    } else {
        meta.scale_label.clone()
    };
    let sheet_display = format!("{} / {}", meta.sheet_index, meta.sheet_total);

    // Band 3 (top left): TITLE
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x0, y_r3],
            max: [x_proj, y1],
        },
        "TITLE",
        &meta.drawing_title,
    );
    // Band 2 (middle-upper left): DWG NO
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x0, y_r2],
            max: [x_proj, y_r3],
        },
        "DWG NO",
        &meta.drawing_number,
    );

    // Band 1: AUTHOR | DATE | MATERIAL
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x0, y_r1],
            max: [x_c1, y_r2],
        },
        "AUTHOR",
        &meta.author,
    );
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x_c1, y_r1],
            max: [x_c2, y_r2],
        },
        "DATE",
        &meta.date,
    );
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x_c2, y_r1],
            max: [x1, y_r2],
        },
        "MATERIAL",
        &meta.material,
    );

    // Band 0 (bottom): SCALE | UNITS | REV | SHEET
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x0, y0],
            max: [x_c1, y_r1],
        },
        "SCALE",
        &scale_display,
    );
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x_c1, y0],
            max: [x_c2, y_r1],
        },
        "UNITS",
        &meta.units,
    );
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x_c2, y0],
            max: [x_c3, y_r1],
        },
        "REV",
        &meta.revision,
    );
    push_cell_label_value(
        out,
        "TITLEBLOCK",
        Rect2D {
            min: [x_c3, y0],
            max: [x1, y_r1],
        },
        "SHEET",
        &sheet_display,
    );

    // ISO 128-30 projection symbol in upper-right cell
    if include_projection_symbol {
        emit_projection_symbol(out, meta.projection, x_proj, y_r2, x1, y1);
    }
}

fn emit_bom_table(
    out: &mut Vec<DxfEntity>,
    bom_rect: Rect2D,
    bom: &BillOfMaterials,
    row_height_mm: f64,
) {
    let x0 = bom_rect.min[0];
    let y0 = bom_rect.min[1];
    let x1 = bom_rect.max[0];
    let y1 = bom_rect.max[1];
    let w = x1 - x0;

    let col_fracs = [0.0, 0.10, 0.32, 0.56, 0.76, 0.86, 1.0];
    let col_xs: Vec<f64> = col_fracs.iter().map(|f| x0 + f * w).collect();
    let total_rows = 1 + bom.rows.len();

    // Horizontal gridlines (bottom to top)
    for k in 0..=total_rows {
        let y = y0 + (k as f64) * row_height_mm;
        push_line(out, "BOM", "CONTINUOUS", x0, y, x1, y);
    }
    // Vertical gridlines
    for &x in &col_xs {
        push_line(out, "BOM", "CONTINUOUS", x, y0, x, y1);
    }

    let text_h = (row_height_mm * 0.42).clamp(1.0, 3.0);
    let text_y_offset = 0.5 * (row_height_mm - text_h);
    let pad_x = (w * 0.008).clamp(0.3, 1.2);

    // Header row at top of BOM table
    let headers = ["ITEM", "PART NO", "NAME", "MATERIAL", "QTY", "MASS(g)"];
    let header_y = y1 - row_height_mm + text_y_offset;
    for (col_idx, header) in headers.iter().enumerate() {
        push_text(
            out,
            "BOM",
            col_xs[col_idx] + pad_x,
            header_y,
            text_h,
            (*header).to_string(),
        );
    }

    // Data rows top-down directly below header
    for (row_idx, row) in bom.rows.iter().enumerate() {
        let row_y0 = y1 - ((row_idx + 2) as f64) * row_height_mm;
        let text_y = row_y0 + text_y_offset;
        let mass_str = match row.total_mass_g {
            Some(m) => format!("{m:.2}"),
            None => "-".to_string(),
        };
        let cells = [
            row.item_no.to_string(),
            sanitize_single_line(&row.part_number),
            sanitize_single_line(&row.name),
            sanitize_single_line(&row.material),
            row.quantity.to_string(),
            mass_str,
        ];
        for (col_idx, cell) in cells.into_iter().enumerate() {
            if !cell.is_empty() {
                push_text(out, "BOM", col_xs[col_idx] + pad_x, text_y, text_h, cell);
            }
        }
    }
}

/// Composes a framed engineering drawing sheet with ISO border, title block, optional projection
/// symbol, optional BOM table, and strictly non-overlapping scaled/placed orthographic views.
pub fn compose_framed_drawing(
    sheet: &DrawingSheet,
    title_block: TitleBlockMetadata,
    bom: Option<BillOfMaterials>,
    options: &SheetFrameOptions,
) -> Result<FramedDrawingSheet, AsmError> {
    // Validate title block metadata
    title_block.validate()?;

    // Validate input sheet geometry & DXF cleanliness
    let _ = sheet_to_entities(sheet)?;

    // Validate sheet size and frame options
    let sheet_size_mm = options.standard.size_mm()?;
    let w = sheet_size_mm[0];
    let h = sheet_size_mm[1];

    let margin = check_finite_f64(options.margin_mm, "SheetFrameOptions.margin_mm")?;
    if margin <= 0.0 || 2.0 * margin >= w || 2.0 * margin >= h {
        return Err(AsmError::InvalidInput {
            context: "compose_framed_drawing".to_string(),
            detail: format!(
                "margin_mm ({margin}) must be > 0 and leave positive inner frame inside {w} x {h} mm"
            ),
        });
    }

    let tb_w = check_finite_f64(
        options.title_block_width_mm,
        "SheetFrameOptions.title_block_width_mm",
    )?;
    let tb_h = check_finite_f64(
        options.title_block_height_mm,
        "SheetFrameOptions.title_block_height_mm",
    )?;
    let bom_row_h = check_finite_f64(
        options.bom_row_height_mm,
        "SheetFrameOptions.bom_row_height_mm",
    )?;
    if tb_w <= 0.0 || tb_h <= 0.0 || bom_row_h <= 0.0 {
        return Err(AsmError::InvalidInput {
            context: "compose_framed_drawing".to_string(),
            detail: format!(
                "title_block_width_mm ({tb_w}), title_block_height_mm ({tb_h}), and bom_row_height_mm ({bom_row_h}) must all be > 0"
            ),
        });
    }

    let inner = Rect2D {
        min: [margin, margin],
        max: [w - margin, h - margin],
    };
    if tb_w > inner.width() || tb_h > inner.height() {
        return Err(AsmError::InvalidInput {
            context: "compose_framed_drawing".to_string(),
            detail: format!(
                "title block ({tb_w} x {tb_h} mm) exceeds inner frame ({:.2} x {:.2} mm)",
                inner.width(),
                inner.height()
            ),
        });
    }

    let tb_rect = Rect2D {
        min: [inner.max[0] - tb_w, inner.min[1]],
        max: [inner.max[0], inner.min[1] + tb_h],
    };

    let bom_rect = if options.include_bom_table {
        if let Some(ref b) = bom {
            let bom_h = ((1 + b.rows.len()) as f64) * bom_row_h;
            if tb_h + bom_h > inner.height() {
                return Err(AsmError::InvalidInput {
                    context: "compose_framed_drawing".to_string(),
                    detail: format!(
                        "title block ({tb_h:.2} mm) + BOM table ({bom_h:.2} mm) exceeds inner frame height ({:.2} mm)",
                        inner.height()
                    ),
                });
            }
            Some(Rect2D {
                min: [tb_rect.min[0], tb_rect.max[1]],
                max: [tb_rect.max[0], tb_rect.max[1] + bom_h],
            })
        } else {
            None
        }
    } else {
        None
    };

    let reserved = Rect2D {
        min: tb_rect.min,
        max: [
            tb_rect.max[0],
            bom_rect.map_or(tb_rect.max[1], |r| r.max[1]),
        ],
    };

    // Build maximal axis-aligned open viewport candidates strictly outside `reserved`
    // and strictly inside `inner` with strictly positive clearance padding.
    let mut candidates: Vec<Rect2D> = Vec::with_capacity(2);
    let raw_candidates = [
        // Left full-height column (strictly left of title block & BOM)
        Rect2D {
            min: [inner.min[0], inner.min[1]],
            max: [reserved.min[0], inner.max[1]],
        },
        // Top full-width band (strictly above title block & BOM)
        Rect2D {
            min: [inner.min[0], reserved.max[1]],
            max: [inner.max[0], inner.max[1]],
        },
    ];
    for cand in raw_candidates {
        let cw = cand.width();
        let ch = cand.height();
        if cw > 1e-3 && ch > 1e-3 {
            let pad_x = (margin * 0.5).min(5.0).min(0.1 * cw);
            let pad_y = (margin * 0.5).min(5.0).min(0.1 * ch);
            if let Some(padded) = cand.inset(pad_x, pad_y) {
                candidates.push(padded);
            }
        }
    }

    if candidates.is_empty() {
        return Err(AsmError::InvalidInput {
            context: "compose_framed_drawing".to_string(),
            detail: "title block and BOM table leave no positive open viewport inside inner border"
                .to_string(),
        });
    }

    let (raw_min, raw_max) = compute_sheet_entity_bounds(sheet);
    let raw_w = (raw_max[0] - raw_min[0]).max(0.0);
    let raw_h = (raw_max[1] - raw_min[1]).max(0.0);

    let (chosen_vp, view_scale) = if options.auto_scale_views {
        let mut best: Option<(Rect2D, f64)> = None;
        for vp in candidates {
            let sx = if raw_w > 1e-12 {
                vp.width() / raw_w
            } else {
                1.0
            };
            let sy = if raw_h > 1e-12 {
                vp.height() / raw_h
            } else {
                1.0
            };
            let s = sx.min(sy).min(1.0);
            let is_better = match best {
                None => true,
                Some((best_vp, best_s)) => {
                    s > best_s + 1e-12
                        || ((s - best_s).abs() <= 1e-12 && vp.area() > best_vp.area())
                }
            };
            if is_better {
                best = Some((vp, s));
            }
        }
        best.ok_or_else(|| AsmError::InvalidInput {
            context: "compose_framed_drawing".to_string(),
            detail: "failed to select open viewport".to_string(),
        })?
    } else {
        let mut best: Option<(Rect2D, f64)> = None;
        for vp in candidates {
            if raw_w <= vp.width() && raw_h <= vp.height() {
                let clearance = (vp.width() - raw_w).min(vp.height() - raw_h);
                if best.is_none_or(|(_, best_c)| clearance > best_c) {
                    best = Some((vp, clearance));
                }
            }
        }
        let (vp, _) = best.ok_or_else(|| AsmError::InvalidInput {
            context: "compose_framed_drawing".to_string(),
            detail: format!(
                "views ({raw_w:.2} x {raw_h:.2} mm) exceed available open viewport with auto_scale_views=false"
            ),
        })?;
        (vp, 1.0)
    };

    check_finite_f64(view_scale, "compose_framed_drawing view_scale")?;
    if view_scale <= 0.0 {
        return Err(AsmError::DegenerateGeometry {
            detail: format!("computed view_scale must be > 0, got {view_scale}"),
        });
    }

    let scaled_w = raw_w * view_scale;
    let scaled_h = raw_h * view_scale;
    let target_min_x = chosen_vp.min[0] + 0.5 * (chosen_vp.width() - scaled_w);
    let target_min_y = chosen_vp.min[1] + 0.5 * (chosen_vp.height() - scaled_h);
    let tx = target_min_x - raw_min[0] * view_scale;
    let ty = target_min_y - raw_min[1] * view_scale;

    let transformed_views: Vec<OrthographicView> = sheet
        .views
        .iter()
        .map(|v| transform_view(v, view_scale, tx, ty))
        .collect();

    let mut new_sheet_min = [f64::INFINITY, f64::INFINITY];
    let mut new_sheet_max = [f64::NEG_INFINITY, f64::NEG_INFINITY];
    for v in &transformed_views {
        update_bounds_point(&mut new_sheet_min, &mut new_sheet_max, v.bounds_min);
        update_bounds_point(&mut new_sheet_min, &mut new_sheet_max, v.bounds_max);
    }

    // Fail-closed post-transform geometric non-overlap check
    let eps = 1e-6;
    let inside_inner = new_sheet_min[0] > inner.min[0] + eps
        && new_sheet_min[1] > inner.min[1] + eps
        && new_sheet_max[0] < inner.max[0] - eps
        && new_sheet_max[1] < inner.max[1] - eps;
    let disjoint_from_reserved =
        new_sheet_max[0] < reserved.min[0] - eps || new_sheet_min[1] > reserved.max[1] + eps;
    if !inside_inner || !disjoint_from_reserved {
        return Err(AsmError::InvalidInput {
            context: "compose_framed_drawing".to_string(),
            detail: "transformed views violate inner border or title block/BOM non-overlap"
                .to_string(),
        });
    }

    let framed_sheet = DrawingSheet {
        title: sheet.title.clone(),
        views: transformed_views,
        sheet_min: new_sheet_min,
        sheet_max: new_sheet_max,
    };

    // Emit frame entities on BORDER, TITLEBLOCK, and BOM layers
    let mut frame_entities = Vec::new();
    push_rect(&mut frame_entities, "BORDER", [0.0, 0.0], [w, h]);
    push_rect(&mut frame_entities, "BORDER", inner.min, inner.max);

    emit_title_block(
        &mut frame_entities,
        tb_rect,
        &title_block,
        view_scale,
        options.include_projection_symbol,
    );

    if let (Some(b_rect), Some(b)) = (bom_rect, bom.as_ref()) {
        emit_bom_table(&mut frame_entities, b_rect, b, bom_row_h);
    }

    Ok(FramedDrawingSheet {
        sheet: framed_sheet,
        standard: options.standard,
        sheet_size_mm,
        view_scale,
        title_block,
        bom,
        frame_entities,
    })
}

fn framed_layers_and_entities(
    framed: &FramedDrawingSheet,
) -> Result<(Vec<String>, Vec<DxfEntity>), AsmError> {
    let w = check_finite_f64(framed.sheet_size_mm[0], "FramedDrawingSheet.sheet_size_mm[0]")?;
    let h = check_finite_f64(framed.sheet_size_mm[1], "FramedDrawingSheet.sheet_size_mm[1]")?;
    if w <= 0.0 || h <= 0.0 {
        return Err(AsmError::InvalidInput {
            context: "FramedDrawingSheet".to_string(),
            detail: format!("sheet_size_mm must be > 0, got {w} x {h} mm"),
        });
    }

    let (sheet_layers, mut entities) = sheet_to_entities(&framed.sheet)?;
    let mut layer_set: BTreeSet<String> = [
        "VISIBLE",
        "HIDDEN",
        "DIMS",
        "TEXT",
        "BORDER",
        "TITLEBLOCK",
        "BOM",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    for layer in sheet_layers {
        layer_set.insert(layer);
    }

    for ent in &framed.frame_entities {
        validate_dxf_entity(ent)?;
        let layer = match ent {
            DxfEntity::Line { layer, .. }
            | DxfEntity::Circle { layer, .. }
            | DxfEntity::Arc { layer, .. }
            | DxfEntity::Text { layer, .. }
            | DxfEntity::Dimension { layer, .. } => layer,
        };
        layer_set.insert(layer.clone());
        entities.push(ent.clone());
    }

    Ok((layer_set.into_iter().collect(), entities))
}

/// Exports a [`FramedDrawingSheet`] to ASCII DXF R12 (`AC1009`, `$INSUNITS=4` mm) declaring all
/// drawing and frame layers (`VISIBLE`, `HIDDEN`, `DIMS`, `TEXT`, `BORDER`, `TITLEBLOCK`, `BOM`).
pub fn export_framed_dxf_r12(framed: &FramedDrawingSheet) -> Result<String, AsmError> {
    let (layers, entities) = framed_layers_and_entities(framed)?;
    write_dxf_r12_entities([0.0, 0.0], framed.sheet_size_mm, &layers, &entities)
}

/// Parses a framed DXF R12 string and verifies exact round-trip parity (headers, layer table,
/// entity counts, layers, linetypes, text contents, and coordinates within `tol_mm`).
pub fn verify_framed_dxf_round_trip(
    framed: &FramedDrawingSheet,
    dxf_text: &str,
    tol_mm: f64,
) -> Result<RoundTripReport, AsmError> {
    let (layers, expected) = framed_layers_and_entities(framed)?;
    verify_entities_round_trip(
        [0.0, 0.0],
        framed.sheet_size_mm,
        Some(&layers),
        &expected,
        dxf_text,
        tol_mm,
    )
}
