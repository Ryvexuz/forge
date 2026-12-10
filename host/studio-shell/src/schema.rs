//! Declarative UI parameter schema shared between Studio inspector UI and Layer-3 `CapabilityPipeline`.

use agent_api::ParameterSpec;

use crate::studios::StudioId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiParamWidget {
    Slider,
    NumericInput,
    ComboBox,
    Toggle,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UiParamSchema {
    pub name: &'static str,
    pub label: &'static str,
    pub param_type: &'static str,
    pub unit_label: &'static str,
    pub widget: UiParamWidget,
    pub required: bool,
    pub default_value: &'static str,
    pub allowed_values: &'static [&'static str],
    pub min_value: Option<f64>,
    pub max_value: Option<f64>,
}

impl UiParamSchema {
    pub fn to_agent_param_spec(&self) -> ParameterSpec {
        ParameterSpec {
            name: self.name.to_string(),
            param_type: self.param_type.to_string(),
            required: self.required,
            description: format!("{} ({})", self.label, self.unit_label),
            allowed_values: self
                .allowed_values
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            min_value: self.min_value,
            max_value: self.max_value,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StudioSchema {
    pub studio: StudioId,
    pub pipeline_id: &'static str,
    pub params: Vec<UiParamSchema>,
}

pub fn studio_parameter_schemas() -> Vec<StudioSchema> {
    vec![
        StudioSchema {
            studio: StudioId::Cad,
            pipeline_id: "cad.brep_solid_and_export",
            params: vec![
                UiParamSchema {
                    name: "solid_kind",
                    label: "B-Rep Solid Preset",
                    param_type: "enum",
                    unit_label: "preset",
                    widget: UiParamWidget::ComboBox,
                    required: true,
                    default_value: "filleted_bracket",
                    allowed_values: &["filleted_bracket", "flanged_plate", "chamfered_block"],
                    min_value: None,
                    max_value: None,
                },
                UiParamSchema {
                    name: "length_mm",
                    label: "Box Length (Z-up X)",
                    param_type: "f64",
                    unit_label: "mm",
                    widget: UiParamWidget::Slider,
                    required: true,
                    default_value: "240.0",
                    allowed_values: &[],
                    min_value: Some(1.0),
                    max_value: Some(10_000.0),
                },
                UiParamSchema {
                    name: "fillet_r_mm",
                    label: "Edge Fillet Radius",
                    param_type: "f64",
                    unit_label: "mm",
                    widget: UiParamWidget::Slider,
                    required: false,
                    default_value: "12.0",
                    allowed_values: &[],
                    min_value: Some(0.0),
                    max_value: Some(500.0),
                },
            ],
        },
        StudioSchema {
            studio: StudioId::SimAnalysis,
            pipeline_id: "sim.fem_elasticity_solve",
            params: vec![
                UiParamSchema {
                    name: "load_kn",
                    label: "Tip / End Load",
                    param_type: "f64",
                    unit_label: "kN",
                    widget: UiParamWidget::Slider,
                    required: true,
                    default_value: "12.0",
                    allowed_values: &[],
                    min_value: Some(0.1),
                    max_value: Some(500.0),
                },
                UiParamSchema {
                    name: "stiffness_gpa",
                    label: "Young's Modulus",
                    param_type: "f64",
                    unit_label: "GPa",
                    widget: UiParamWidget::Slider,
                    required: true,
                    default_value: "200.0",
                    allowed_values: &[],
                    min_value: Some(1.0),
                    max_value: Some(1000.0),
                },
                UiParamSchema {
                    name: "length_m",
                    label: "Span Length",
                    param_type: "f64",
                    unit_label: "m",
                    widget: UiParamWidget::NumericInput,
                    required: true,
                    default_value: "2.0",
                    allowed_values: &[],
                    min_value: Some(0.05),
                    max_value: Some(20.0),
                },
            ],
        },
        StudioSchema {
            studio: StudioId::Eda,
            pipeline_id: "eda.pcb_drc_and_fab",
            params: vec![
                UiParamSchema {
                    name: "min_clearance_mm",
                    label: "Min Copper Clearance",
                    param_type: "f64",
                    unit_label: "mm",
                    widget: UiParamWidget::NumericInput,
                    required: true,
                    default_value: "0.20",
                    allowed_values: &[],
                    min_value: Some(0.05),
                    max_value: Some(5.0),
                },
                UiParamSchema {
                    name: "min_edge_clearance_mm",
                    label: "Board Edge Clearance",
                    param_type: "f64",
                    unit_label: "mm",
                    widget: UiParamWidget::NumericInput,
                    required: true,
                    default_value: "0.30",
                    allowed_values: &[],
                    min_value: Some(0.05),
                    max_value: Some(5.0),
                },
                UiParamSchema {
                    name: "active_layer",
                    label: "Active Copper Layer",
                    param_type: "enum",
                    unit_label: "layer",
                    widget: UiParamWidget::ComboBox,
                    required: true,
                    default_value: "top",
                    allowed_values: &["top", "bottom"],
                    min_value: None,
                    max_value: None,
                },
            ],
        },
        StudioSchema {
            studio: StudioId::Dcc,
            pipeline_id: "dcc.physics_pathtrace_export",
            params: vec![
                UiParamSchema {
                    name: "samples_per_pixel",
                    label: "Path Tracer SPP",
                    param_type: "u32",
                    unit_label: "spp",
                    widget: UiParamWidget::Slider,
                    required: true,
                    default_value: "8",
                    allowed_values: &[],
                    min_value: Some(1.0),
                    max_value: Some(1024.0),
                },
                UiParamSchema {
                    name: "denoise",
                    label: "Joint A-Trous Denoise",
                    param_type: "bool",
                    unit_label: "flag",
                    widget: UiParamWidget::Toggle,
                    required: false,
                    default_value: "true",
                    allowed_values: &["true", "false"],
                    min_value: None,
                    max_value: None,
                },
            ],
        },
    ]
}
