use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::drawing::{Dimension2D, DrawingSheet, EdgeVisibility};
use crate::error::AsmError;
use crate::math::{Vec2, check_finite_f64};

#[derive(Debug, Clone, PartialEq)]
pub enum DxfEntity {
    Line {
        layer: String,
        linetype: String,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Circle {
        layer: String,
        linetype: String,
        cx: f64,
        cy: f64,
        radius: f64,
    },
    Arc {
        layer: String,
        linetype: String,
        cx: f64,
        cy: f64,
        radius: f64,
        start_angle_deg: f64,
        end_angle_deg: f64,
    },
    Text {
        layer: String,
        x: f64,
        y: f64,
        height: f64,
        text: String,
    },
    Dimension {
        layer: String,
        p1_x: f64,
        p1_y: f64,
        p2_x: f64,
        p2_y: f64,
        def_x: f64,
        def_y: f64,
        text_mid_x: f64,
        text_mid_y: f64,
        measurement: f64,
        text_override: String,
        dim_type: i32,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DxfDocument {
    pub acad_version: String,
    pub ext_min: Vec2,
    pub ext_max: Vec2,
    pub layers: Vec<String>,
    pub entities: Vec<DxfEntity>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoundTripReport {
    pub entity_count: usize,
    pub line_count: usize,
    pub circle_count: usize,
    pub arc_count: usize,
    pub text_count: usize,
    pub dimension_count: usize,
    pub max_coord_error_mm: f64,
    pub ext_min: Vec2,
    pub ext_max: Vec2,
}

fn layer_and_ltype(vis: EdgeVisibility) -> (&'static str, &'static str) {
    match vis {
        EdgeVisibility::Visible => ("VISIBLE", "CONTINUOUS"),
        EdgeVisibility::Hidden => ("HIDDEN", "DASHED"),
    }
}

pub(crate) fn sheet_to_entities(
    sheet: &DrawingSheet,
) -> Result<(Vec<String>, Vec<DxfEntity>), AsmError> {
    if sheet.views.is_empty() {
        return Err(AsmError::InvalidInput {
            context: "export_dxf_r12".to_string(),
            detail: "DrawingSheet has no views".to_string(),
        });
    }
    check_finite_f64(sheet.sheet_min[0], "sheet_min[0]")?;
    check_finite_f64(sheet.sheet_min[1], "sheet_min[1]")?;
    check_finite_f64(sheet.sheet_max[0], "sheet_max[0]")?;
    check_finite_f64(sheet.sheet_max[1], "sheet_max[1]")?;

    let mut layer_set: BTreeSet<String> = ["VISIBLE", "HIDDEN", "DIMS", "TEXT"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut entities = Vec::new();

    for view in &sheet.views {
        for e in &view.edges {
            check_finite_f64(e.start[0], "edge start.x")?;
            check_finite_f64(e.start[1], "edge start.y")?;
            check_finite_f64(e.end[0], "edge end.x")?;
            check_finite_f64(e.end[1], "edge end.y")?;
            let (layer, linetype) = layer_and_ltype(e.visibility);
            entities.push(DxfEntity::Line {
                layer: layer.to_string(),
                linetype: linetype.to_string(),
                x1: e.start[0],
                y1: e.start[1],
                x2: e.end[0],
                y2: e.end[1],
            });
        }
        for c in &view.circles {
            check_finite_f64(c.center[0], "circle cx")?;
            check_finite_f64(c.center[1], "circle cy")?;
            let r = check_finite_f64(c.radius, "circle radius")?;
            if r <= 0.0 {
                return Err(AsmError::DegenerateGeometry {
                    detail: format!("circle radius must be > 0, got {r}"),
                });
            }
            let (layer, linetype) = layer_and_ltype(c.visibility);
            entities.push(DxfEntity::Circle {
                layer: layer.to_string(),
                linetype: linetype.to_string(),
                cx: c.center[0],
                cy: c.center[1],
                radius: r,
            });
        }
        for a in &view.arcs {
            check_finite_f64(a.center[0], "arc cx")?;
            check_finite_f64(a.center[1], "arc cy")?;
            let r = check_finite_f64(a.radius, "arc radius")?;
            if r <= 0.0 {
                return Err(AsmError::DegenerateGeometry {
                    detail: format!("arc radius must be > 0, got {r}"),
                });
            }
            check_finite_f64(a.start_angle_deg, "arc start_angle_deg")?;
            check_finite_f64(a.end_angle_deg, "arc end_angle_deg")?;
            let (layer, linetype) = layer_and_ltype(a.visibility);
            entities.push(DxfEntity::Arc {
                layer: layer.to_string(),
                linetype: linetype.to_string(),
                cx: a.center[0],
                cy: a.center[1],
                radius: r,
                start_angle_deg: a.start_angle_deg,
                end_angle_deg: a.end_angle_deg,
            });
        }
        for lbl in &view.labels {
            check_finite_f64(lbl.position[0], "text x")?;
            check_finite_f64(lbl.position[1], "text y")?;
            let h = check_finite_f64(lbl.height_mm, "text height")?;
            if h <= 0.0 {
                return Err(AsmError::InvalidInput {
                    context: "export_dxf_r12".to_string(),
                    detail: format!("text height must be > 0, got {h}"),
                });
            }
            if lbl.layer.trim().is_empty() {
                return Err(AsmError::InvalidInput {
                    context: "export_dxf_r12".to_string(),
                    detail: "text layer must not be empty".to_string(),
                });
            }
            if lbl.content.contains('\n') || lbl.content.contains('\r') {
                return Err(AsmError::InvalidInput {
                    context: "export_dxf_r12".to_string(),
                    detail: "text content must not contain line breaks".to_string(),
                });
            }
            layer_set.insert(lbl.layer.clone());
            entities.push(DxfEntity::Text {
                layer: lbl.layer.clone(),
                x: lbl.position[0],
                y: lbl.position[1],
                height: h,
                text: lbl.content.clone(),
            });
        }
        for dim in &view.dimensions {
            match dim {
                Dimension2D::Linear {
                    p1,
                    p2,
                    dim_line_pos,
                    value_mm,
                    label,
                } => {
                    check_finite_f64(p1[0], "dim p1.x")?;
                    check_finite_f64(p1[1], "dim p1.y")?;
                    check_finite_f64(p2[0], "dim p2.x")?;
                    check_finite_f64(p2[1], "dim p2.y")?;
                    check_finite_f64(dim_line_pos[0], "dim def.x")?;
                    check_finite_f64(dim_line_pos[1], "dim def.y")?;
                    let val = check_finite_f64(*value_mm, "dim measurement")?;
                    if label.contains('\n') || label.contains('\r') {
                        return Err(AsmError::InvalidInput {
                            context: "export_dxf_r12".to_string(),
                            detail: "dimension label must not contain line breaks".to_string(),
                        });
                    }
                    entities.push(DxfEntity::Dimension {
                        layer: "DIMS".to_string(),
                        p1_x: p1[0],
                        p1_y: p1[1],
                        p2_x: p2[0],
                        p2_y: p2[1],
                        def_x: dim_line_pos[0],
                        def_y: dim_line_pos[1],
                        text_mid_x: dim_line_pos[0],
                        text_mid_y: dim_line_pos[1],
                        measurement: val,
                        text_override: label.clone(),
                        dim_type: 32,
                    });
                }
                Dimension2D::Diameter {
                    center,
                    radius_mm,
                    leader_pos,
                    value_mm,
                    label,
                } => {
                    check_finite_f64(center[0], "diam center.x")?;
                    check_finite_f64(center[1], "diam center.y")?;
                    let r = check_finite_f64(*radius_mm, "diam radius_mm")?;
                    if r <= 0.0 {
                        return Err(AsmError::DegenerateGeometry {
                            detail: format!("diameter dimension radius_mm must be > 0, got {r}"),
                        });
                    }
                    check_finite_f64(leader_pos[0], "diam leader_pos.x")?;
                    check_finite_f64(leader_pos[1], "diam leader_pos.y")?;
                    let val = check_finite_f64(*value_mm, "diam measurement")?;
                    if label.contains('\n') || label.contains('\r') {
                        return Err(AsmError::InvalidInput {
                            context: "export_dxf_r12".to_string(),
                            detail: "dimension label must not contain line breaks".to_string(),
                        });
                    }
                    entities.push(DxfEntity::Dimension {
                        layer: "DIMS".to_string(),
                        p1_x: center[0] - r,
                        p1_y: center[1],
                        p2_x: center[0] + r,
                        p2_y: center[1],
                        def_x: leader_pos[0],
                        def_y: leader_pos[1],
                        text_mid_x: leader_pos[0],
                        text_mid_y: leader_pos[1],
                        measurement: val,
                        text_override: label.clone(),
                        dim_type: 3,
                    });
                }
            }
        }
    }

    if entities.is_empty() {
        return Err(AsmError::DegenerateGeometry {
            detail: "DrawingSheet produced 0 DXF entities".to_string(),
        });
    }

    Ok((layer_set.into_iter().collect(), entities))
}

fn push_group_str(out: &mut String, code: i32, val: &str) {
    let _ = writeln!(out, "{code:>3}\n{val}");
}

fn push_group_i32(out: &mut String, code: i32, val: i32) {
    let _ = writeln!(out, "{code:>3}\n{val}");
}

fn push_group_f64(out: &mut String, code: i32, val: f64) {
    let clean = if val.abs() < 1e-12 { 0.0 } else { val };
    let mut s = format!("{clean:.8}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" {
        s = "0".to_string();
    }
    let _ = writeln!(out, "{code:>3}\n{s}");
}

fn check_dxf_token(val: &str, context: &str, allow_empty: bool) -> Result<(), AsmError> {
    if !allow_empty && val.trim().is_empty() {
        return Err(AsmError::InvalidInput {
            context: context.to_string(),
            detail: "DXF string field must not be empty".to_string(),
        });
    }
    if val.contains('\n') || val.contains('\r') || val.contains('\0') {
        return Err(AsmError::InvalidInput {
            context: context.to_string(),
            detail: "DXF string field must not contain line breaks or NUL".to_string(),
        });
    }
    Ok(())
}

pub(crate) fn validate_dxf_entity(ent: &DxfEntity) -> Result<(), AsmError> {
    match ent {
        DxfEntity::Line {
            layer,
            linetype,
            x1,
            y1,
            x2,
            y2,
        } => {
            check_dxf_token(layer, "DxfEntity::Line.layer", false)?;
            check_dxf_token(linetype, "DxfEntity::Line.linetype", false)?;
            check_finite_f64(*x1, "DxfEntity::Line.x1")?;
            check_finite_f64(*y1, "DxfEntity::Line.y1")?;
            check_finite_f64(*x2, "DxfEntity::Line.x2")?;
            check_finite_f64(*y2, "DxfEntity::Line.y2")?;
        }
        DxfEntity::Circle {
            layer,
            linetype,
            cx,
            cy,
            radius,
        } => {
            check_dxf_token(layer, "DxfEntity::Circle.layer", false)?;
            check_dxf_token(linetype, "DxfEntity::Circle.linetype", false)?;
            check_finite_f64(*cx, "DxfEntity::Circle.cx")?;
            check_finite_f64(*cy, "DxfEntity::Circle.cy")?;
            let r = check_finite_f64(*radius, "DxfEntity::Circle.radius")?;
            if r <= 0.0 {
                return Err(AsmError::DegenerateGeometry {
                    detail: format!("circle radius must be > 0, got {r}"),
                });
            }
        }
        DxfEntity::Arc {
            layer,
            linetype,
            cx,
            cy,
            radius,
            start_angle_deg,
            end_angle_deg,
        } => {
            check_dxf_token(layer, "DxfEntity::Arc.layer", false)?;
            check_dxf_token(linetype, "DxfEntity::Arc.linetype", false)?;
            check_finite_f64(*cx, "DxfEntity::Arc.cx")?;
            check_finite_f64(*cy, "DxfEntity::Arc.cy")?;
            let r = check_finite_f64(*radius, "DxfEntity::Arc.radius")?;
            if r <= 0.0 {
                return Err(AsmError::DegenerateGeometry {
                    detail: format!("arc radius must be > 0, got {r}"),
                });
            }
            check_finite_f64(*start_angle_deg, "DxfEntity::Arc.start_angle_deg")?;
            check_finite_f64(*end_angle_deg, "DxfEntity::Arc.end_angle_deg")?;
        }
        DxfEntity::Text {
            layer,
            x,
            y,
            height,
            text,
        } => {
            check_dxf_token(layer, "DxfEntity::Text.layer", false)?;
            check_dxf_token(text, "DxfEntity::Text.text", true)?;
            check_finite_f64(*x, "DxfEntity::Text.x")?;
            check_finite_f64(*y, "DxfEntity::Text.y")?;
            let h = check_finite_f64(*height, "DxfEntity::Text.height")?;
            if h <= 0.0 {
                return Err(AsmError::InvalidInput {
                    context: "DxfEntity::Text.height".to_string(),
                    detail: format!("text height must be > 0, got {h}"),
                });
            }
        }
        DxfEntity::Dimension {
            layer,
            p1_x,
            p1_y,
            p2_x,
            p2_y,
            def_x,
            def_y,
            text_mid_x,
            text_mid_y,
            measurement,
            text_override,
            ..
        } => {
            check_dxf_token(layer, "DxfEntity::Dimension.layer", false)?;
            check_dxf_token(text_override, "DxfEntity::Dimension.text_override", true)?;
            check_finite_f64(*p1_x, "DxfEntity::Dimension.p1_x")?;
            check_finite_f64(*p1_y, "DxfEntity::Dimension.p1_y")?;
            check_finite_f64(*p2_x, "DxfEntity::Dimension.p2_x")?;
            check_finite_f64(*p2_y, "DxfEntity::Dimension.p2_y")?;
            check_finite_f64(*def_x, "DxfEntity::Dimension.def_x")?;
            check_finite_f64(*def_y, "DxfEntity::Dimension.def_y")?;
            check_finite_f64(*text_mid_x, "DxfEntity::Dimension.text_mid_x")?;
            check_finite_f64(*text_mid_y, "DxfEntity::Dimension.text_mid_y")?;
            check_finite_f64(*measurement, "DxfEntity::Dimension.measurement")?;
        }
    }
    Ok(())
}

pub(crate) fn write_dxf_r12_entities(
    ext_min: Vec2,
    ext_max: Vec2,
    layers: &[String],
    entities: &[DxfEntity],
) -> Result<String, AsmError> {
    check_finite_f64(ext_min[0], "ext_min[0]")?;
    check_finite_f64(ext_min[1], "ext_min[1]")?;
    check_finite_f64(ext_max[0], "ext_max[0]")?;
    check_finite_f64(ext_max[1], "ext_max[1]")?;
    if entities.is_empty() {
        return Err(AsmError::DegenerateGeometry {
            detail: "DXF entity list is empty".to_string(),
        });
    }
    for layer in layers {
        check_dxf_token(layer, "write_dxf_r12_entities.layer", false)?;
    }
    for ent in entities {
        validate_dxf_entity(ent)?;
    }

    let mut out = String::with_capacity(entities.len() * 128 + 1024);

    // HEADER section
    push_group_str(&mut out, 0, "SECTION");
    push_group_str(&mut out, 2, "HEADER");
    push_group_str(&mut out, 9, "$ACADVER");
    push_group_str(&mut out, 1, "AC1009");
    push_group_str(&mut out, 9, "$INSUNITS");
    push_group_i32(&mut out, 70, 4);
    push_group_str(&mut out, 9, "$EXTMIN");
    push_group_f64(&mut out, 10, ext_min[0]);
    push_group_f64(&mut out, 20, ext_min[1]);
    push_group_f64(&mut out, 30, 0.0);
    push_group_str(&mut out, 9, "$EXTMAX");
    push_group_f64(&mut out, 10, ext_max[0]);
    push_group_f64(&mut out, 20, ext_max[1]);
    push_group_f64(&mut out, 30, 0.0);
    push_group_str(&mut out, 0, "ENDSEC");

    // TABLES section
    push_group_str(&mut out, 0, "SECTION");
    push_group_str(&mut out, 2, "TABLES");

    // LTYPE table
    push_group_str(&mut out, 0, "TABLE");
    push_group_str(&mut out, 2, "LTYPE");
    push_group_i32(&mut out, 70, 2);
    push_group_str(&mut out, 0, "LTYPE");
    push_group_str(&mut out, 2, "CONTINUOUS");
    push_group_i32(&mut out, 70, 0);
    push_group_str(&mut out, 3, "Solid line");
    push_group_i32(&mut out, 72, 65);
    push_group_i32(&mut out, 73, 0);
    push_group_f64(&mut out, 40, 0.0);
    push_group_str(&mut out, 0, "LTYPE");
    push_group_str(&mut out, 2, "DASHED");
    push_group_i32(&mut out, 70, 0);
    push_group_str(&mut out, 3, "Dashed __ __ __");
    push_group_i32(&mut out, 72, 65);
    push_group_i32(&mut out, 73, 2);
    push_group_f64(&mut out, 40, 6.0);
    push_group_f64(&mut out, 49, 4.0);
    push_group_f64(&mut out, 49, -2.0);
    push_group_str(&mut out, 0, "ENDTAB");

    // LAYER table
    push_group_str(&mut out, 0, "TABLE");
    push_group_str(&mut out, 2, "LAYER");
    push_group_i32(&mut out, 70, layers.len() as i32);
    for layer in layers {
        push_group_str(&mut out, 0, "LAYER");
        push_group_str(&mut out, 2, layer);
        push_group_i32(&mut out, 70, 0);
        let (color, ltype) = match layer.as_str() {
            "VISIBLE" => (7, "CONTINUOUS"),
            "HIDDEN" => (8, "DASHED"),
            "DIMS" => (2, "CONTINUOUS"),
            "TEXT" => (3, "CONTINUOUS"),
            "BORDER" => (7, "CONTINUOUS"),
            "TITLEBLOCK" => (7, "CONTINUOUS"),
            "BOM" => (5, "CONTINUOUS"),
            _ => (7, "CONTINUOUS"),
        };
        push_group_i32(&mut out, 62, color);
        push_group_str(&mut out, 6, ltype);
    }
    push_group_str(&mut out, 0, "ENDTAB");

    // STYLE table
    push_group_str(&mut out, 0, "TABLE");
    push_group_str(&mut out, 2, "STYLE");
    push_group_i32(&mut out, 70, 1);
    push_group_str(&mut out, 0, "STYLE");
    push_group_str(&mut out, 2, "STANDARD");
    push_group_i32(&mut out, 70, 0);
    push_group_f64(&mut out, 40, 0.0);
    push_group_f64(&mut out, 41, 1.0);
    push_group_f64(&mut out, 50, 0.0);
    push_group_i32(&mut out, 71, 0);
    push_group_f64(&mut out, 42, 2.5);
    push_group_str(&mut out, 3, "txt");
    push_group_str(&mut out, 4, "");
    push_group_str(&mut out, 0, "ENDTAB");

    push_group_str(&mut out, 0, "ENDSEC");

    // ENTITIES section
    push_group_str(&mut out, 0, "SECTION");
    push_group_str(&mut out, 2, "ENTITIES");

    for ent in entities {
        match ent {
            DxfEntity::Line {
                layer,
                linetype,
                x1,
                y1,
                x2,
                y2,
            } => {
                push_group_str(&mut out, 0, "LINE");
                push_group_str(&mut out, 8, layer);
                push_group_str(&mut out, 6, linetype);
                push_group_f64(&mut out, 10, *x1);
                push_group_f64(&mut out, 20, *y1);
                push_group_f64(&mut out, 30, 0.0);
                push_group_f64(&mut out, 11, *x2);
                push_group_f64(&mut out, 21, *y2);
                push_group_f64(&mut out, 31, 0.0);
            }
            DxfEntity::Circle {
                layer,
                linetype,
                cx,
                cy,
                radius,
            } => {
                push_group_str(&mut out, 0, "CIRCLE");
                push_group_str(&mut out, 8, layer);
                push_group_str(&mut out, 6, linetype);
                push_group_f64(&mut out, 10, *cx);
                push_group_f64(&mut out, 20, *cy);
                push_group_f64(&mut out, 30, 0.0);
                push_group_f64(&mut out, 40, *radius);
            }
            DxfEntity::Arc {
                layer,
                linetype,
                cx,
                cy,
                radius,
                start_angle_deg,
                end_angle_deg,
            } => {
                push_group_str(&mut out, 0, "ARC");
                push_group_str(&mut out, 8, layer);
                push_group_str(&mut out, 6, linetype);
                push_group_f64(&mut out, 10, *cx);
                push_group_f64(&mut out, 20, *cy);
                push_group_f64(&mut out, 30, 0.0);
                push_group_f64(&mut out, 40, *radius);
                push_group_f64(&mut out, 50, *start_angle_deg);
                push_group_f64(&mut out, 51, *end_angle_deg);
            }
            DxfEntity::Text {
                layer,
                x,
                y,
                height,
                text,
            } => {
                push_group_str(&mut out, 0, "TEXT");
                push_group_str(&mut out, 8, layer);
                push_group_f64(&mut out, 10, *x);
                push_group_f64(&mut out, 20, *y);
                push_group_f64(&mut out, 30, 0.0);
                push_group_f64(&mut out, 40, *height);
                push_group_str(&mut out, 1, text);
            }
            DxfEntity::Dimension {
                layer,
                p1_x,
                p1_y,
                p2_x,
                p2_y,
                def_x,
                def_y,
                text_mid_x,
                text_mid_y,
                measurement,
                text_override,
                dim_type,
            } => {
                push_group_str(&mut out, 0, "DIMENSION");
                push_group_str(&mut out, 8, layer);
                push_group_f64(&mut out, 10, *def_x);
                push_group_f64(&mut out, 20, *def_y);
                push_group_f64(&mut out, 30, 0.0);
                push_group_f64(&mut out, 11, *text_mid_x);
                push_group_f64(&mut out, 21, *text_mid_y);
                push_group_f64(&mut out, 31, 0.0);
                push_group_i32(&mut out, 70, *dim_type);
                push_group_str(&mut out, 1, text_override);
                push_group_f64(&mut out, 13, *p1_x);
                push_group_f64(&mut out, 23, *p1_y);
                push_group_f64(&mut out, 33, 0.0);
                push_group_f64(&mut out, 14, *p2_x);
                push_group_f64(&mut out, 24, *p2_y);
                push_group_f64(&mut out, 34, 0.0);
                push_group_f64(&mut out, 42, *measurement);
            }
        }
    }

    push_group_str(&mut out, 0, "ENDSEC");
    push_group_str(&mut out, 0, "EOF");
    Ok(out)
}

pub fn export_dxf_r12(sheet: &DrawingSheet) -> Result<String, AsmError> {
    let (layers, entities) = sheet_to_entities(sheet)?;
    write_dxf_r12_entities(sheet.sheet_min, sheet.sheet_max, &layers, &entities)
}

struct GroupPair<'a> {
    line: usize,
    code: i32,
    val: &'a str,
}

fn tokenize_dxf(input: &str) -> Result<Vec<GroupPair<'_>>, AsmError> {
    if input.is_empty() {
        return Err(AsmError::DxfFormat {
            line: 1,
            detail: "empty DXF input".to_string(),
        });
    }
    if input.contains('\0') {
        return Err(AsmError::DxfFormat {
            line: 1,
            detail: "NUL byte in DXF input".to_string(),
        });
    }
    let mut lines: Vec<&str> = input
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    if lines.is_empty() || !lines.len().is_multiple_of(2) {
        return Err(AsmError::DxfFormat {
            line: lines.len(),
            detail: "DXF group-code/value lines are truncated (odd line count)".to_string(),
        });
    }
    let mut pairs = Vec::with_capacity(lines.len() / 2);
    for idx in (0..lines.len()).step_by(2) {
        let code_line = idx + 1;
        let code_str = lines[idx].trim();
        let code = code_str.parse::<i32>().map_err(|_| AsmError::DxfFormat {
            line: code_line,
            detail: format!("invalid DXF group code `{code_str}`"),
        })?;
        pairs.push(GroupPair {
            line: code_line,
            code,
            val: lines[idx + 1],
        });
    }
    Ok(pairs)
}

fn parse_dxf_f64(val: &str, line: usize, label: &str) -> Result<f64, AsmError> {
    let trimmed = val.trim();
    let v = trimmed.parse::<f64>().map_err(|_| AsmError::DxfFormat {
        line,
        detail: format!("invalid float `{trimmed}` for {label}"),
    })?;
    if !v.is_finite() {
        return Err(AsmError::DxfFormat {
            line,
            detail: format!("non-finite float `{trimmed}` for {label}"),
        });
    }
    Ok(v)
}

fn parse_dxf_i32(val: &str, line: usize, label: &str) -> Result<i32, AsmError> {
    let trimmed = val.trim();
    trimmed.parse::<i32>().map_err(|_| AsmError::DxfFormat {
        line,
        detail: format!("invalid integer `{trimmed}` for {label}"),
    })
}

pub fn parse_dxf_r12(input: &str) -> Result<DxfDocument, AsmError> {
    parse_dxf(input, false)
}

// Unitless R12 drawings remain readable. A verified round trip of our own
// output must also preserve its explicit millimetre declaration.
fn parse_dxf(input: &str, require_mm: bool) -> Result<DxfDocument, AsmError> {
    let pairs = tokenize_dxf(input)?;
    let mut idx = 0usize;

    let expect_pair = |pos: &mut usize, exp_code: i32, exp_val: &str| -> Result<(), AsmError> {
        let p = pairs.get(*pos).ok_or_else(|| AsmError::DxfFormat {
            line: pairs.last().map_or(1, |x| x.line),
            detail: format!("unexpected EOF; expected ({exp_code}, {exp_val})"),
        })?;
        if p.code != exp_code || p.val.trim() != exp_val {
            return Err(AsmError::DxfFormat {
                line: p.line,
                detail: format!(
                    "expected ({exp_code}, {exp_val}), got ({}, {})",
                    p.code,
                    p.val.trim()
                ),
            });
        }
        *pos += 1;
        Ok(())
    };

    // 1. HEADER
    expect_pair(&mut idx, 0, "SECTION")?;
    expect_pair(&mut idx, 2, "HEADER")?;
    let mut acad_version: Option<String> = None;
    let mut ext_min_x: Option<f64> = None;
    let mut ext_min_y: Option<f64> = None;
    let mut ext_max_x: Option<f64> = None;
    let mut ext_max_y: Option<f64> = None;
    let mut cur_var: Option<&str> = None;
    let mut units_seen = false;

    loop {
        let p = pairs.get(idx).ok_or_else(|| AsmError::DxfFormat {
            line: pairs.last().map_or(1, |x| x.line),
            detail: "unterminated HEADER section".to_string(),
        })?;
        if p.code == 0 {
            if p.val.trim() == "ENDSEC" {
                idx += 1;
                break;
            }
            return Err(AsmError::DxfFormat {
                line: p.line,
                detail: format!("unexpected group 0 `{}` inside HEADER", p.val.trim()),
            });
        }
        if p.code == 9 {
            cur_var = Some(p.val.trim());
            if cur_var == Some("$INSUNITS") {
                if units_seen || !pairs.get(idx + 1).is_some_and(|value| value.code == 70) {
                    return Err(AsmError::DxfFormat {
                        line: p.line,
                        detail: "expected one $INSUNITS declaration with code 70".to_string(),
                    });
                }
                units_seen = true;
            }
        } else {
            match (cur_var, p.code) {
                (Some("$INSUNITS"), _) => {
                    if pairs[idx - 1].code != 9 || parse_dxf_i32(p.val, p.line, "$INSUNITS")? != 4 {
                        return Err(AsmError::DxfFormat {
                            line: p.line,
                            detail: "expected one $INSUNITS value of 4 (millimetres)".to_string(),
                        });
                    }
                }
                (Some("$ACADVER"), 1) => acad_version = Some(p.val.trim().to_string()),
                (Some("$EXTMIN"), 10) => {
                    ext_min_x = Some(parse_dxf_f64(p.val, p.line, "$EXTMIN.x")?);
                }
                (Some("$EXTMIN"), 20) => {
                    ext_min_y = Some(parse_dxf_f64(p.val, p.line, "$EXTMIN.y")?);
                }
                (Some("$EXTMAX"), 10) => {
                    ext_max_x = Some(parse_dxf_f64(p.val, p.line, "$EXTMAX.x")?);
                }
                (Some("$EXTMAX"), 20) => {
                    ext_max_y = Some(parse_dxf_f64(p.val, p.line, "$EXTMAX.y")?);
                }
                _ => {}
            }
        }
        idx += 1;
    }

    if require_mm && !units_seen {
        return Err(AsmError::DxfFormat {
            line: 1,
            detail: "missing $INSUNITS in HEADER".to_string(),
        });
    }
    let acad_version = acad_version.ok_or_else(|| AsmError::DxfFormat {
        line: 1,
        detail: "missing $ACADVER in HEADER".to_string(),
    })?;
    if acad_version != "AC1009" {
        return Err(AsmError::DxfFormat {
            line: 1,
            detail: format!("unsupported $ACADVER `{acad_version}`, expected AC1009"),
        });
    }
    let ext_min = [
        ext_min_x.ok_or_else(|| AsmError::DxfFormat {
            line: 1,
            detail: "missing $EXTMIN X in HEADER".to_string(),
        })?,
        ext_min_y.ok_or_else(|| AsmError::DxfFormat {
            line: 1,
            detail: "missing $EXTMIN Y in HEADER".to_string(),
        })?,
    ];
    let ext_max = [
        ext_max_x.ok_or_else(|| AsmError::DxfFormat {
            line: 1,
            detail: "missing $EXTMAX X in HEADER".to_string(),
        })?,
        ext_max_y.ok_or_else(|| AsmError::DxfFormat {
            line: 1,
            detail: "missing $EXTMAX Y in HEADER".to_string(),
        })?,
    ];

    // 2. TABLES
    expect_pair(&mut idx, 0, "SECTION")?;
    expect_pair(&mut idx, 2, "TABLES")?;
    let mut layers = Vec::new();
    let mut in_layer_table = false;
    let mut reading_layer_entry = false;

    loop {
        let p = pairs.get(idx).ok_or_else(|| AsmError::DxfFormat {
            line: pairs.last().map_or(1, |x| x.line),
            detail: "unterminated TABLES section".to_string(),
        })?;
        if p.code == 0 {
            let v = p.val.trim();
            if v == "ENDSEC" {
                idx += 1;
                break;
            } else if v == "TABLE" {
                reading_layer_entry = false;
                if let Some(next_p) = pairs.get(idx + 1)
                    && next_p.code == 2
                {
                    in_layer_table = next_p.val.trim() == "LAYER";
                }
            } else if v == "ENDTAB" {
                in_layer_table = false;
                reading_layer_entry = false;
            } else {
                reading_layer_entry = v == "LAYER" && in_layer_table;
            }
        } else if reading_layer_entry && p.code == 2 {
            let lname = p.val.trim();
            if lname.is_empty() {
                return Err(AsmError::DxfFormat {
                    line: p.line,
                    detail: "empty LAYER name in TABLES".to_string(),
                });
            }
            layers.push(lname.to_string());
        }
        idx += 1;
    }

    // 3. ENTITIES
    expect_pair(&mut idx, 0, "SECTION")?;
    expect_pair(&mut idx, 2, "ENTITIES")?;
    let mut entities = Vec::new();

    while idx < pairs.len() {
        let p = &pairs[idx];
        if p.code != 0 {
            return Err(AsmError::DxfFormat {
                line: p.line,
                detail: format!("expected group code 0 in ENTITIES, got {}", p.code),
            });
        }
        let kind = p.val.trim();
        let ent_line = p.line;
        idx += 1;
        if kind == "ENDSEC" {
            break;
        }

        let start_idx = idx;
        while idx < pairs.len() && pairs[idx].code != 0 {
            idx += 1;
        }
        if idx >= pairs.len() {
            return Err(AsmError::DxfFormat {
                line: ent_line,
                detail: format!("truncated entity `{kind}` before ENDSEC"),
            });
        }
        let slice = &pairs[start_idx..idx];

        match kind {
            "LINE" => {
                let mut layer = None;
                let mut linetype = "CONTINUOUS".to_string();
                let (mut x1, mut y1, mut x2, mut y2) = (None, None, None, None);
                for gp in slice {
                    match gp.code {
                        8 => layer = Some(gp.val.trim().to_string()),
                        6 => linetype = gp.val.trim().to_string(),
                        10 => x1 = Some(parse_dxf_f64(gp.val, gp.line, "LINE.x1")?),
                        20 => y1 = Some(parse_dxf_f64(gp.val, gp.line, "LINE.y1")?),
                        30 | 31 => {
                            let _ = parse_dxf_f64(gp.val, gp.line, "LINE.z")?;
                        }
                        11 => x2 = Some(parse_dxf_f64(gp.val, gp.line, "LINE.x2")?),
                        21 => y2 = Some(parse_dxf_f64(gp.val, gp.line, "LINE.y2")?),
                        _ => {}
                    }
                }
                entities.push(DxfEntity::Line {
                    layer: layer.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "LINE missing layer (code 8)".to_string(),
                    })?,
                    linetype,
                    x1: x1.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "LINE missing x1 (code 10)".to_string(),
                    })?,
                    y1: y1.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "LINE missing y1 (code 20)".to_string(),
                    })?,
                    x2: x2.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "LINE missing x2 (code 11)".to_string(),
                    })?,
                    y2: y2.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "LINE missing y2 (code 21)".to_string(),
                    })?,
                });
            }
            "CIRCLE" => {
                let mut layer = None;
                let mut linetype = "CONTINUOUS".to_string();
                let (mut cx, mut cy, mut radius) = (None, None, None);
                for gp in slice {
                    match gp.code {
                        8 => layer = Some(gp.val.trim().to_string()),
                        6 => linetype = gp.val.trim().to_string(),
                        10 => cx = Some(parse_dxf_f64(gp.val, gp.line, "CIRCLE.cx")?),
                        20 => cy = Some(parse_dxf_f64(gp.val, gp.line, "CIRCLE.cy")?),
                        30 => {
                            let _ = parse_dxf_f64(gp.val, gp.line, "CIRCLE.cz")?;
                        }
                        40 => radius = Some(parse_dxf_f64(gp.val, gp.line, "CIRCLE.radius")?),
                        _ => {}
                    }
                }
                let r = radius.ok_or_else(|| AsmError::DxfFormat {
                    line: ent_line,
                    detail: "CIRCLE missing radius (code 40)".to_string(),
                })?;
                if r <= 0.0 {
                    return Err(AsmError::DxfFormat {
                        line: ent_line,
                        detail: format!("CIRCLE radius must be > 0, got {r}"),
                    });
                }
                entities.push(DxfEntity::Circle {
                    layer: layer.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "CIRCLE missing layer (code 8)".to_string(),
                    })?,
                    linetype,
                    cx: cx.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "CIRCLE missing cx (code 10)".to_string(),
                    })?,
                    cy: cy.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "CIRCLE missing cy (code 20)".to_string(),
                    })?,
                    radius: r,
                });
            }
            "ARC" => {
                let mut layer = None;
                let mut linetype = "CONTINUOUS".to_string();
                let (mut cx, mut cy, mut radius, mut start_a, mut end_a) =
                    (None, None, None, None, None);
                for gp in slice {
                    match gp.code {
                        8 => layer = Some(gp.val.trim().to_string()),
                        6 => linetype = gp.val.trim().to_string(),
                        10 => cx = Some(parse_dxf_f64(gp.val, gp.line, "ARC.cx")?),
                        20 => cy = Some(parse_dxf_f64(gp.val, gp.line, "ARC.cy")?),
                        30 => {
                            let _ = parse_dxf_f64(gp.val, gp.line, "ARC.cz")?;
                        }
                        40 => radius = Some(parse_dxf_f64(gp.val, gp.line, "ARC.radius")?),
                        50 => start_a = Some(parse_dxf_f64(gp.val, gp.line, "ARC.start_angle")?),
                        51 => end_a = Some(parse_dxf_f64(gp.val, gp.line, "ARC.end_angle")?),
                        _ => {}
                    }
                }
                let r = radius.ok_or_else(|| AsmError::DxfFormat {
                    line: ent_line,
                    detail: "ARC missing radius (code 40)".to_string(),
                })?;
                if r <= 0.0 {
                    return Err(AsmError::DxfFormat {
                        line: ent_line,
                        detail: format!("ARC radius must be > 0, got {r}"),
                    });
                }
                entities.push(DxfEntity::Arc {
                    layer: layer.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "ARC missing layer (code 8)".to_string(),
                    })?,
                    linetype,
                    cx: cx.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "ARC missing cx (code 10)".to_string(),
                    })?,
                    cy: cy.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "ARC missing cy (code 20)".to_string(),
                    })?,
                    radius: r,
                    start_angle_deg: start_a.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "ARC missing start_angle (code 50)".to_string(),
                    })?,
                    end_angle_deg: end_a.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "ARC missing end_angle (code 51)".to_string(),
                    })?,
                });
            }
            "TEXT" => {
                let mut layer = None;
                let (mut x, mut y, mut height, mut text) = (None, None, None, None);
                for gp in slice {
                    match gp.code {
                        8 => layer = Some(gp.val.trim().to_string()),
                        10 => x = Some(parse_dxf_f64(gp.val, gp.line, "TEXT.x")?),
                        20 => y = Some(parse_dxf_f64(gp.val, gp.line, "TEXT.y")?),
                        30 => {
                            let _ = parse_dxf_f64(gp.val, gp.line, "TEXT.z")?;
                        }
                        40 => height = Some(parse_dxf_f64(gp.val, gp.line, "TEXT.height")?),
                        1 => text = Some(gp.val.to_string()),
                        _ => {}
                    }
                }
                let h = height.ok_or_else(|| AsmError::DxfFormat {
                    line: ent_line,
                    detail: "TEXT missing height (code 40)".to_string(),
                })?;
                if h <= 0.0 {
                    return Err(AsmError::DxfFormat {
                        line: ent_line,
                        detail: format!("TEXT height must be > 0, got {h}"),
                    });
                }
                entities.push(DxfEntity::Text {
                    layer: layer.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "TEXT missing layer (code 8)".to_string(),
                    })?,
                    x: x.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "TEXT missing x (code 10)".to_string(),
                    })?,
                    y: y.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "TEXT missing y (code 20)".to_string(),
                    })?,
                    height: h,
                    text: text.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "TEXT missing content (code 1)".to_string(),
                    })?,
                });
            }
            "DIMENSION" => {
                let mut layer = None;
                let (mut def_x, mut def_y) = (None, None);
                let (mut mid_x, mut mid_y) = (None, None);
                let (mut p1_x, mut p1_y) = (None, None);
                let (mut p2_x, mut p2_y) = (None, None);
                let mut dim_type = None;
                let mut text_override = None;
                let mut measurement = None;
                let mut seen = BTreeSet::new();
                for gp in slice {
                    if matches!(
                        gp.code,
                        1 | 8 | 10 | 11 | 13 | 14 | 20 | 21 | 23 | 24 | 30 | 31 | 33 | 34 | 42 | 70
                    ) && !seen.insert(gp.code)
                    {
                        return Err(AsmError::DxfFormat {
                            line: gp.line,
                            detail: format!("duplicate DIMENSION field (code {})", gp.code),
                        });
                    }
                    match gp.code {
                        8 => layer = Some(gp.val.trim().to_string()),
                        10 => def_x = Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.def_x")?),
                        20 => def_y = Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.def_y")?),
                        11 => mid_x = Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.mid_x")?),
                        21 => mid_y = Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.mid_y")?),
                        13 => p1_x = Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.p1_x")?),
                        23 => p1_y = Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.p1_y")?),
                        14 => p2_x = Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.p2_x")?),
                        24 => p2_y = Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.p2_y")?),
                        30 | 31 | 33 | 34 => {
                            let _ = parse_dxf_f64(gp.val, gp.line, "DIMENSION.z")?;
                        }
                        70 => {
                            dim_type = Some(parse_dxf_i32(gp.val, gp.line, "DIMENSION.dim_type")?)
                        }
                        1 => text_override = Some(gp.val.to_string()),
                        42 => {
                            measurement =
                                Some(parse_dxf_f64(gp.val, gp.line, "DIMENSION.measurement")?);
                        }
                        _ => {}
                    }
                }
                entities.push(DxfEntity::Dimension {
                    layer: layer.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing layer (code 8)".to_string(),
                    })?,
                    p1_x: p1_x.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing p1_x (code 13)".to_string(),
                    })?,
                    p1_y: p1_y.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing p1_y (code 23)".to_string(),
                    })?,
                    p2_x: p2_x.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing p2_x (code 14)".to_string(),
                    })?,
                    p2_y: p2_y.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing p2_y (code 24)".to_string(),
                    })?,
                    def_x: def_x.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing def_x (code 10)".to_string(),
                    })?,
                    def_y: def_y.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing def_y (code 20)".to_string(),
                    })?,
                    text_mid_x: mid_x.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing text_mid_x (code 11)".to_string(),
                    })?,
                    text_mid_y: mid_y.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing text_mid_y (code 21)".to_string(),
                    })?,
                    measurement: measurement.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing measurement (code 42)".to_string(),
                    })?,
                    text_override: text_override.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing text_override (code 1)".to_string(),
                    })?,
                    dim_type: dim_type.ok_or_else(|| AsmError::DxfFormat {
                        line: ent_line,
                        detail: "DIMENSION missing dim_type (code 70)".to_string(),
                    })?,
                });
            }
            other => {
                return Err(AsmError::DxfFormat {
                    line: ent_line,
                    detail: format!("unsupported entity `{other}` in ENTITIES"),
                });
            }
        }
    }

    if entities.is_empty() {
        return Err(AsmError::DxfFormat {
            line: 1,
            detail: "ENTITIES section is empty".to_string(),
        });
    }

    expect_pair(&mut idx, 0, "EOF")?;
    if idx != pairs.len() {
        return Err(AsmError::DxfFormat {
            line: pairs[idx].line,
            detail: "trailing DXF content after EOF".to_string(),
        });
    }

    Ok(DxfDocument {
        acad_version,
        ext_min,
        ext_max,
        layers,
        entities,
    })
}

pub(crate) fn verify_entities_round_trip(
    expected_ext_min: Vec2,
    expected_ext_max: Vec2,
    expected_layers: Option<&[String]>,
    expected: &[DxfEntity],
    dxf_text: &str,
    tol_mm: f64,
) -> Result<RoundTripReport, AsmError> {
    let tol = check_finite_f64(tol_mm, "verify_dxf_round_trip tol_mm")?;
    if tol <= 0.0 {
        return Err(AsmError::InvalidInput {
            context: "verify_dxf_round_trip".to_string(),
            detail: format!("tol_mm must be > 0, got {tol}"),
        });
    }

    let doc = parse_dxf(dxf_text, true)?;

    if let Some(exp_layers) = expected_layers
        && doc.layers != exp_layers
    {
        return Err(AsmError::RoundTripMismatch {
            detail: format!(
                "layer table mismatch: expected {:?}, parsed {:?}",
                exp_layers, doc.layers
            ),
        });
    }

    let mut max_err = 0.0_f64;
    let check_close = |a: f64, b: f64, ctx: &str, max_err: &mut f64| -> Result<(), AsmError> {
        let diff = (a - b).abs();
        if diff > *max_err {
            *max_err = diff;
        }
        if diff > tol {
            return Err(AsmError::RoundTripMismatch {
                detail: format!(
                    "{ctx}: expected {a}, parsed {b} (diff={diff:.3e} > tol={tol:.3e})"
                ),
            });
        }
        Ok(())
    };

    check_close(
        expected_ext_min[0],
        doc.ext_min[0],
        "ext_min.x",
        &mut max_err,
    )?;
    check_close(
        expected_ext_min[1],
        doc.ext_min[1],
        "ext_min.y",
        &mut max_err,
    )?;
    check_close(
        expected_ext_max[0],
        doc.ext_max[0],
        "ext_max.x",
        &mut max_err,
    )?;
    check_close(
        expected_ext_max[1],
        doc.ext_max[1],
        "ext_max.y",
        &mut max_err,
    )?;

    if expected.len() != doc.entities.len() {
        return Err(AsmError::RoundTripMismatch {
            detail: format!(
                "entity count mismatch: expected {}, parsed {}",
                expected.len(),
                doc.entities.len()
            ),
        });
    }

    let mut line_count = 0usize;
    let mut circle_count = 0usize;
    let mut arc_count = 0usize;
    let mut text_count = 0usize;
    let mut dimension_count = 0usize;

    for (idx, (exp, got)) in expected.iter().zip(doc.entities.iter()).enumerate() {
        match (exp, got) {
            (
                DxfEntity::Line {
                    layer: el,
                    linetype: elt,
                    x1: ex1,
                    y1: ey1,
                    x2: ex2,
                    y2: ey2,
                },
                DxfEntity::Line {
                    layer: gl,
                    linetype: glt,
                    x1: gx1,
                    y1: gy1,
                    x2: gx2,
                    y2: gy2,
                },
            ) => {
                if el != gl || elt != glt {
                    return Err(AsmError::RoundTripMismatch {
                        detail: format!("entity {idx} LINE metadata mismatch"),
                    });
                }
                check_close(*ex1, *gx1, "LINE.x1", &mut max_err)?;
                check_close(*ey1, *gy1, "LINE.y1", &mut max_err)?;
                check_close(*ex2, *gx2, "LINE.x2", &mut max_err)?;
                check_close(*ey2, *gy2, "LINE.y2", &mut max_err)?;
                line_count += 1;
            }
            (
                DxfEntity::Circle {
                    layer: el,
                    linetype: elt,
                    cx: ecx,
                    cy: ecy,
                    radius: er,
                },
                DxfEntity::Circle {
                    layer: gl,
                    linetype: glt,
                    cx: gcx,
                    cy: gcy,
                    radius: gr,
                },
            ) => {
                if el != gl || elt != glt {
                    return Err(AsmError::RoundTripMismatch {
                        detail: format!("entity {idx} CIRCLE metadata mismatch"),
                    });
                }
                check_close(*ecx, *gcx, "CIRCLE.cx", &mut max_err)?;
                check_close(*ecy, *gcy, "CIRCLE.cy", &mut max_err)?;
                check_close(*er, *gr, "CIRCLE.radius", &mut max_err)?;
                circle_count += 1;
            }
            (
                DxfEntity::Arc {
                    layer: el,
                    linetype: elt,
                    cx: ecx,
                    cy: ecy,
                    radius: er,
                    start_angle_deg: esa,
                    end_angle_deg: eea,
                },
                DxfEntity::Arc {
                    layer: gl,
                    linetype: glt,
                    cx: gcx,
                    cy: gcy,
                    radius: gr,
                    start_angle_deg: gsa,
                    end_angle_deg: gea,
                },
            ) => {
                if el != gl || elt != glt {
                    return Err(AsmError::RoundTripMismatch {
                        detail: format!("entity {idx} ARC metadata mismatch"),
                    });
                }
                check_close(*ecx, *gcx, "ARC.cx", &mut max_err)?;
                check_close(*ecy, *gcy, "ARC.cy", &mut max_err)?;
                check_close(*er, *gr, "ARC.radius", &mut max_err)?;
                check_close(*esa, *gsa, "ARC.start_angle", &mut max_err)?;
                check_close(*eea, *gea, "ARC.end_angle", &mut max_err)?;
                arc_count += 1;
            }
            (
                DxfEntity::Text {
                    layer: el,
                    x: ex,
                    y: ey,
                    height: eh,
                    text: et,
                },
                DxfEntity::Text {
                    layer: gl,
                    x: gx,
                    y: gy,
                    height: gh,
                    text: gt,
                },
            ) => {
                if el != gl || et != gt {
                    return Err(AsmError::RoundTripMismatch {
                        detail: format!("entity {idx} TEXT metadata mismatch"),
                    });
                }
                check_close(*ex, *gx, "TEXT.x", &mut max_err)?;
                check_close(*ey, *gy, "TEXT.y", &mut max_err)?;
                check_close(*eh, *gh, "TEXT.height", &mut max_err)?;
                text_count += 1;
            }
            (
                DxfEntity::Dimension {
                    layer: el,
                    p1_x: ep1x,
                    p1_y: ep1y,
                    p2_x: ep2x,
                    p2_y: ep2y,
                    def_x: edx,
                    def_y: edy,
                    text_mid_x: emx,
                    text_mid_y: emy,
                    measurement: emeas,
                    text_override: eovr,
                    dim_type: edt,
                },
                DxfEntity::Dimension {
                    layer: gl,
                    p1_x: gp1x,
                    p1_y: gp1y,
                    p2_x: gp2x,
                    p2_y: gp2y,
                    def_x: gdx,
                    def_y: gdy,
                    text_mid_x: gmx,
                    text_mid_y: gmy,
                    measurement: gmeas,
                    text_override: govr,
                    dim_type: gdt,
                },
            ) => {
                if el != gl || eovr != govr || edt != gdt {
                    return Err(AsmError::RoundTripMismatch {
                        detail: format!("entity {idx} DIMENSION metadata mismatch"),
                    });
                }
                check_close(*ep1x, *gp1x, "DIMENSION.p1_x", &mut max_err)?;
                check_close(*ep1y, *gp1y, "DIMENSION.p1_y", &mut max_err)?;
                check_close(*ep2x, *gp2x, "DIMENSION.p2_x", &mut max_err)?;
                check_close(*ep2y, *gp2y, "DIMENSION.p2_y", &mut max_err)?;
                check_close(*edx, *gdx, "DIMENSION.def_x", &mut max_err)?;
                check_close(*edy, *gdy, "DIMENSION.def_y", &mut max_err)?;
                check_close(*emx, *gmx, "DIMENSION.text_mid_x", &mut max_err)?;
                check_close(*emy, *gmy, "DIMENSION.text_mid_y", &mut max_err)?;
                check_close(*emeas, *gmeas, "DIMENSION.measurement", &mut max_err)?;
                dimension_count += 1;
            }
            _ => {
                return Err(AsmError::RoundTripMismatch {
                    detail: format!("entity {idx} variant mismatch"),
                });
            }
        }
    }

    Ok(RoundTripReport {
        entity_count: doc.entities.len(),
        line_count,
        circle_count,
        arc_count,
        text_count,
        dimension_count,
        max_coord_error_mm: max_err,
        ext_min: doc.ext_min,
        ext_max: doc.ext_max,
    })
}

pub fn verify_dxf_round_trip(
    sheet: &DrawingSheet,
    dxf_text: &str,
    tol_mm: f64,
) -> Result<RoundTripReport, AsmError> {
    let (_, expected) = sheet_to_entities(sheet)?;
    verify_entities_round_trip(
        sheet.sheet_min,
        sheet.sheet_max,
        None,
        &expected,
        dxf_text,
        tol_mm,
    )
}
