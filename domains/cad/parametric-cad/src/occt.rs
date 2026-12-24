use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::PI;

use brep_kernel::brep::{SketchPlaneFrame, TopoRole};
use brep_kernel::config::BrepConfig;
use brep_kernel::occt_native::{
    OcctEdgeCurve, OcctMassProps, OcctPlane, OcctProfile2D, OcctProfileLoop2D,
    OcctProfileSegment2D, OcctShape, OcctShapeCounts, OcctTessellation,
};

use crate::codec::{decode_document, encode_document};
use crate::constrained_sketch::solve_constrained_sketch_on_frame;
use crate::features::{SolvedSketch, solve_sketch_on_frame};
use crate::history::{
    Command, CommandHistory, apply_command_to_document, get_dimension_value,
    get_feature_param_value, unapply_command_from_document,
};
use crate::model::{
    BooleanOpKind, CircleSketchSpec, CylinderEnd, DimensionAxis, EdgeSelector, ExtrudeCutSpec,
    ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, FilletSetSpec, HoleSpec, PartDocument,
    ProfileSegment2D, SemanticRef, SketchConstraint, SketchPlane, SketchPoint, SketchSegment,
    SketchSpec,
};
use crate::schedule::{dirty_descendants, evaluation_order, full_evaluation_order, validate_dag};
use crate::settings::{ParametricConfig, ParametricError};
use crate::transaction::{FailedProposal, PartSession};

/// Standard feature IDs for the canonical parametric flanged bracket preset.
pub const FLANGE_SKETCH_ID: FeatureId = FeatureId(1);
pub const FLANGE_EXTRUDE_ID: FeatureId = FeatureId(2);
pub const BOSS_SKETCH_ID: FeatureId = FeatureId(3);
pub const BOSS_EXTRUDE_ID: FeatureId = FeatureId(4);
pub const BORE_SKETCH_ID: FeatureId = FeatureId(5);
pub const BORE_CUT_ID: FeatureId = FeatureId(6);
pub const MOUNT_HOLES_ID: FeatureId = FeatureId(7);
pub const BOSS_FILLET_ID: FeatureId = FeatureId(8);

/// Parameters for the canonical multi-feature flanged bracket (all dimensions in mm).
///
/// Features authored in order:
/// 1. `FLANGE_SKETCH_ID` (1): rectangular base flange sketch (`flange_w` x `flange_d`) on `XY`.
/// 2. `FLANGE_EXTRUDE_ID` (2): base flange extrusion (`flange_t`).
/// 3. `BOSS_SKETCH_ID` (3): circular boss profile on top of flange (`boss_r`).
/// 4. `BOSS_EXTRUDE_ID` (4): attached cylindrical boss fused onto flange (`boss_h`).
/// 5. `BORE_SKETCH_ID` (5): circular central bore profile on top of boss (`bore_r`).
/// 6. `BORE_CUT_ID` (6): through-all central bore `ExtrudeCut`.
/// 7. `MOUNT_HOLES_ID` (7): 4 corner through-all mounting holes (`hole_r`).
/// 8. `BOSS_FILLET_ID` (8): boss-to-flange circular junction fillet (`fillet_r`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlangedBracketParams {
    pub flange_width_mm: f64,
    pub flange_depth_mm: f64,
    pub flange_thickness_mm: f64,
    pub boss_radius_mm: f64,
    pub boss_height_mm: f64,
    pub bore_radius_mm: f64,
    pub mount_hole_radius_mm: f64,
    pub mount_hole_inset_mm: f64,
    pub fillet_radius_mm: f64,
}

impl Default for FlangedBracketParams {
    fn default() -> Self {
        Self {
            flange_width_mm: 100.0,
            flange_depth_mm: 80.0,
            flange_thickness_mm: 12.0,
            boss_radius_mm: 22.0,
            boss_height_mm: 18.0,
            bore_radius_mm: 10.0,
            mount_hole_radius_mm: 4.5,
            mount_hole_inset_mm: 14.0,
            fillet_radius_mm: 2.5,
        }
    }
}

impl FlangedBracketParams {
    /// Exact analytic volume (mm^3) of the flanged bracket, including the toroidal boss-to-flange fillet.
    pub fn analytic_volume_mm3(&self) -> f64 {
        let flange = self.flange_width_mm * self.flange_depth_mm * self.flange_thickness_mm;
        let boss = PI * self.boss_radius_mm * self.boss_radius_mm * self.boss_height_mm;
        let bore = PI
            * self.bore_radius_mm
            * self.bore_radius_mm
            * (self.flange_thickness_mm + self.boss_height_mm);
        let holes = 4.0
            * PI
            * self.mount_hole_radius_mm
            * self.mount_hole_radius_mm
            * self.flange_thickness_mm;
        let r = self.fillet_radius_mm;
        let big_r = self.boss_radius_mm;
        let fillet = if r > 0.0 {
            2.0 * PI * r * r * (big_r * (1.0 - PI / 4.0) + r * (5.0 / 6.0 - PI / 4.0))
        } else {
            0.0
        };
        flange + boss - bore - holes + fillet
    }
}

/// Builds the construction command sequence for a parametric multi-feature flanged bracket.
pub fn build_flanged_bracket_commands(params: FlangedBracketParams) -> Vec<Command> {
    let w = params.flange_width_mm;
    let d = params.flange_depth_mm;
    let cx = w * 0.5;
    let cy = d * 0.5;
    let inset = params.mount_hole_inset_mm;

    let flange_sketch = FeatureNode {
        id: FLANGE_SKETCH_ID,
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::XY,
            points: vec![
                SketchPoint {
                    id: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchPoint {
                    id: 1,
                    x: w,
                    y: 0.0,
                },
                SketchPoint { id: 2, x: w, y: d },
                SketchPoint {
                    id: 3,
                    x: 0.0,
                    y: d,
                },
            ],
            segments: vec![
                SketchSegment {
                    id: 0,
                    start: 0,
                    end: 1,
                },
                SketchSegment {
                    id: 1,
                    start: 1,
                    end: 2,
                },
                SketchSegment {
                    id: 2,
                    start: 2,
                    end: 3,
                },
                SketchSegment {
                    id: 3,
                    start: 3,
                    end: 0,
                },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint {
                    point: 0,
                    x: 0.0,
                    y: 0.0,
                },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: "flange_w".into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: w,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "flange_d".into(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Y,
                    value_mm: d,
                },
                SketchConstraint::Horizontal { p1: 3, p2: 2 },
                SketchConstraint::Vertical { p1: 0, p2: 3 },
            ],
        }),
    };

    let flange_extrude = FeatureNode {
        id: FLANGE_EXTRUDE_ID,
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FLANGE_SKETCH_ID,
            base_solid: None,
            attach_face: None,
            height_mm: params.flange_thickness_mm,
            height_dim_name: Some("flange_t".into()),
            direction_sign: 1,
        }),
    };

    let flange_top_ref = SemanticRef::FaceByProvenance {
        owner_feature: FLANGE_EXTRUDE_ID,
        role: TopoRole::CapEnd,
        local_id: 0,
    };

    let boss_sketch = FeatureNode {
        id: BOSS_SKETCH_ID,
        kind: FeatureKind::CircleSketch(CircleSketchSpec {
            plane: SketchPlane::OnParentFace {
                parent: FLANGE_EXTRUDE_ID,
                face: flange_top_ref.clone(),
            },
            center_u_mm: cx,
            center_v_mm: cy,
            radius_mm: params.boss_radius_mm,
            radius_dim_name: Some("boss_r".into()),
        }),
    };

    let boss_extrude = FeatureNode {
        id: BOSS_EXTRUDE_ID,
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: BOSS_SKETCH_ID,
            base_solid: Some(FLANGE_EXTRUDE_ID),
            attach_face: Some(flange_top_ref.clone()),
            height_mm: params.boss_height_mm,
            height_dim_name: Some("boss_h".into()),
            direction_sign: 1,
        }),
    };

    let boss_top_ref = SemanticRef::FaceByProvenance {
        owner_feature: BOSS_EXTRUDE_ID,
        role: TopoRole::BossTop,
        local_id: 0,
    };

    let bore_sketch = FeatureNode {
        id: BORE_SKETCH_ID,
        kind: FeatureKind::CircleSketch(CircleSketchSpec {
            plane: SketchPlane::OnParentFace {
                parent: BOSS_EXTRUDE_ID,
                face: boss_top_ref,
            },
            center_u_mm: cx,
            center_v_mm: cy,
            radius_mm: params.bore_radius_mm,
            radius_dim_name: Some("bore_r".into()),
        }),
    };

    let bore_cut = FeatureNode {
        id: BORE_CUT_ID,
        kind: FeatureKind::ExtrudeCut(ExtrudeCutSpec {
            sketch: BORE_SKETCH_ID,
            target_solid: BOSS_EXTRUDE_ID,
            depth_mm: params.flange_thickness_mm + params.boss_height_mm,
            depth_dim_name: Some("bore_depth".into()),
            direction_sign: -1,
            through_all: true,
        }),
    };

    let mount_holes = FeatureNode {
        id: MOUNT_HOLES_ID,
        kind: FeatureKind::Hole(HoleSpec {
            target_solid: BORE_CUT_ID,
            plane: SketchPlane::OnParentFace {
                parent: FLANGE_EXTRUDE_ID,
                face: flange_top_ref,
            },
            centers_uv: vec![
                [inset, inset],
                [w - inset, inset],
                [w - inset, d - inset],
                [inset, d - inset],
            ],
            radius_mm: params.mount_hole_radius_mm,
            radius_dim_name: Some("hole_r".into()),
            depth_mm: params.flange_thickness_mm,
            depth_dim_name: Some("hole_depth".into()),
            direction_sign: -1,
            through_all: true,
        }),
    };

    let boss_fillet = FeatureNode {
        id: BOSS_FILLET_ID,
        kind: FeatureKind::FilletSet(FilletSetSpec {
            target_solid: MOUNT_HOLES_ID,
            selector: EdgeSelector::CircularJunction {
                cylinder_feature: BOSS_EXTRUDE_ID,
                end: CylinderEnd::Start,
            },
            radius_mm: params.fillet_radius_mm,
            radius_dim_name: Some("fillet_r".into()),
        }),
    };

    vec![
        Command::AddFeature(flange_sketch),
        Command::AddFeature(flange_extrude),
        Command::AddFeature(boss_sketch),
        Command::AddFeature(boss_extrude),
        Command::AddFeature(bore_sketch),
        Command::AddFeature(bore_cut),
        Command::AddFeature(mount_holes),
        Command::AddFeature(boss_fillet),
    ]
}

/// Builds a `PartDocument` for the canonical multi-feature flanged bracket.
pub fn build_flanged_bracket_document(
    params: FlangedBracketParams,
) -> Result<PartDocument, ParametricError> {
    let cfg = ParametricConfig::default_config()?;
    let mut doc = PartDocument::new();
    for cmd in build_flanged_bracket_commands(params) {
        let _ = apply_command_to_document(&mut doc, &cmd, &cfg)?;
    }
    doc.validate(&cfg)?;
    Ok(doc)
}

/// Result of evaluating a parametric `PartDocument` with OCCT.
#[derive(Debug)]
pub struct OcctPartEval {
    pub final_shape: Option<OcctShape>,
    pub intermediate_shapes: BTreeMap<FeatureId, OcctShape>,
    pub solved_sketches: BTreeMap<FeatureId, SolvedSketch>,
    pub mass_properties: Option<OcctMassProps>,
    pub counts: Option<OcctShapeCounts>,
}

impl OcctPartEval {
    pub fn empty() -> Self {
        Self {
            final_shape: None,
            intermediate_shapes: BTreeMap::new(),
            solved_sketches: BTreeMap::new(),
            mass_properties: None,
            counts: None,
        }
    }

    pub fn final_shape(&self) -> Option<&OcctShape> {
        self.final_shape.as_ref()
    }

    pub fn shape(&self, id: FeatureId) -> Option<&OcctShape> {
        self.intermediate_shapes.get(&id)
    }

    pub fn mass_properties(&self) -> Option<OcctMassProps> {
        self.mass_properties
    }

    pub fn counts(&self) -> Option<OcctShapeCounts> {
        self.counts
    }

    pub fn tessellate(
        &self,
        lin_deflection: f64,
        ang_deflection: f64,
    ) -> Result<OcctTessellation, ParametricError> {
        let shape = self
            .final_shape
            .as_ref()
            .ok_or_else(|| ParametricError::geometry("no active solid in OCCT part evaluation"))?;
        shape
            .tessellate(lin_deflection, ang_deflection, false, 1e-7)
            .map_err(ParametricError::from)
    }
}

/// Per-commit regeneration statistics for [`OcctPartSession`].
///
/// After every successful commit `evaluated_features` and `reused_features` are disjoint
/// and their union is exactly the set of active (non-suppressed) features of the
/// committed document. Lists are in dependency evaluation order (evaluated / reused) or
/// ascending id order (removed / inactive).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OcctRegenStats {
    /// Active features rebuilt in OCCT during this regeneration.
    pub evaluated_features: Vec<FeatureId>,
    /// Active features whose cached OCCT results were reused unchanged.
    pub reused_features: Vec<FeatureId>,
    /// Features present in the previous document but absent from the committed one.
    pub removed_features: Vec<FeatureId>,
    /// Features present in the committed document but inactive (suppressed or
    /// downstream of a suppressed feature).
    pub inactive_features: Vec<FeatureId>,
}

/// Transactional parametric CAD session backed by live OCCT B-rep evaluation.
///
/// Mirrors [`PartSession`]'s command history, dimension editing, undo/redo, suppression,
/// canonical `PCAD_V1` serialization, and atomic rollback semantics while evaluating
/// the full feature tree (including `ExtrudeCut`, `Boolean`, `Hole`, `CircleSketch`,
/// `ProfileSketch`, `FilletSet`, `Revolve`, `Fillet`, and `Chamfer`) directly in OCCT.
#[derive(Debug)]
pub struct OcctPartSession {
    config: ParametricConfig,
    brep_config: BrepConfig,
    document: PartDocument,
    revision: u64,
    feature_revisions: BTreeMap<FeatureId, u64>,
    eval: OcctPartEval,
    history: CommandHistory,
    last_failed_proposal: Option<FailedProposal>,
    occt_sketches: BTreeMap<FeatureId, SolvedOcctSketch>,
    metas: BTreeMap<FeatureId, SolidMeta>,
    last_regen_stats: Option<OcctRegenStats>,
}

impl OcctPartSession {
    pub fn new(config: ParametricConfig) -> Result<Self, ParametricError> {
        let brep_config = config.to_brep_config()?;
        Ok(Self {
            config,
            brep_config,
            document: PartDocument::new(),
            revision: 0,
            feature_revisions: BTreeMap::new(),
            eval: OcctPartEval::empty(),
            history: CommandHistory::new(),
            last_failed_proposal: None,
            occt_sketches: BTreeMap::new(),
            metas: BTreeMap::new(),
            last_regen_stats: None,
        })
    }

    pub fn from_document(
        doc: PartDocument,
        history: CommandHistory,
        config: ParametricConfig,
    ) -> Result<Self, ParametricError> {
        let brep_config = config.to_brep_config()?;
        doc.validate(&config)?;
        validate_dag(&doc, &config)?;
        history.validate(&config)?;

        let rev = doc.revision;
        let full = evaluate_document_occt_with_caches(&doc, &config, &brep_config)
            .map_err(|(_fid, err)| err)?;
        let _ = encode_document(&doc, &history, &config)?;
        let OcctFullEval {
            eval,
            occt_sketches,
            metas,
            evaluated,
            inactive,
        } = full;
        let last_regen_stats = Some(OcctRegenStats {
            evaluated_features: evaluated,
            reused_features: Vec::new(),
            removed_features: Vec::new(),
            inactive_features: inactive.iter().copied().collect(),
        });

        let mut feature_revisions = BTreeMap::new();
        for node in &doc.features {
            if !inactive.contains(&node.id) {
                feature_revisions.insert(node.id, rev);
            }
        }

        Ok(Self {
            config,
            brep_config,
            document: doc,
            revision: rev,
            feature_revisions,
            eval,
            history,
            last_failed_proposal: None,
            occt_sketches,
            metas,
            last_regen_stats,
        })
    }

    pub fn load_from_str(encoded: &str, config: ParametricConfig) -> Result<Self, ParametricError> {
        let (doc, history) = decode_document(encoded, &config)?;
        Self::from_document(doc, history, config)
    }

    pub fn from_part_session(session: &PartSession) -> Result<Self, ParametricError> {
        Self::from_document(
            session.document().clone(),
            session.history().clone(),
            session.config().clone(),
        )
    }

    /// Creates a live OCCT session pre-populated with the canonical multi-feature flanged bracket.
    pub fn flanged_bracket_preset(
        params: FlangedBracketParams,
        config: ParametricConfig,
    ) -> Result<Self, ParametricError> {
        let mut session = Self::new(config)?;
        for cmd in build_flanged_bracket_commands(params) {
            session.apply_command(cmd)?;
        }
        Ok(session)
    }

    pub fn config(&self) -> &ParametricConfig {
        &self.config
    }

    pub fn brep_config(&self) -> &BrepConfig {
        &self.brep_config
    }

    pub fn document(&self) -> &PartDocument {
        &self.document
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn feature_revisions(&self) -> &BTreeMap<FeatureId, u64> {
        &self.feature_revisions
    }

    pub fn history(&self) -> &CommandHistory {
        &self.history
    }

    pub fn last_failed_proposal(&self) -> Option<&FailedProposal> {
        self.last_failed_proposal.as_ref()
    }

    pub fn eval(&self) -> &OcctPartEval {
        &self.eval
    }

    /// Statistics of the most recent successful regeneration, or `None` for a fresh
    /// empty session that has not committed anything yet. Failed edits leave this
    /// unchanged.
    pub fn last_regen_stats(&self) -> Option<&OcctRegenStats> {
        self.last_regen_stats.as_ref()
    }

    pub fn final_shape(&self) -> Option<&OcctShape> {
        self.eval.final_shape()
    }

    pub fn shape(&self, id: FeatureId) -> Option<&OcctShape> {
        self.eval.shape(id)
    }

    pub fn mass_properties(&self) -> Option<OcctMassProps> {
        self.eval.mass_properties()
    }

    pub fn counts(&self) -> Option<OcctShapeCounts> {
        self.eval.counts()
    }

    pub fn tessellate(
        &self,
        lin_deflection: f64,
        ang_deflection: f64,
    ) -> Result<OcctTessellation, ParametricError> {
        self.eval.tessellate(lin_deflection, ang_deflection)
    }

    pub fn save_to_string(&self) -> Result<String, ParametricError> {
        encode_document(&self.document, &self.history, &self.config)
    }

    pub fn save_and_reopen(&self) -> Result<Self, ParametricError> {
        let encoded = self.save_to_string()?;
        Self::load_from_str(&encoded, self.config.clone())
    }

    fn next_revision(&self) -> Result<u64, ParametricError> {
        self.revision
            .checked_add(1)
            .ok_or_else(|| ParametricError::resource_limit("part revision exhausted"))
    }

    pub fn set_suppressed(
        &mut self,
        feature_id: FeatureId,
        suppressed: bool,
    ) -> Result<(), ParametricError> {
        self.apply_command(Command::SetSuppressed {
            feature_id,
            suppressed,
        })
    }

    pub fn apply_command(&mut self, cmd: Command) -> Result<(), ParametricError> {
        self.apply_command_checked(cmd, |_| Ok(()))
    }

    fn apply_command_checked(
        &mut self,
        cmd: Command,
        check: impl FnOnce(&OcctPartEval) -> Result<(), ParametricError>,
    ) -> Result<(), ParametricError> {
        let cand_rev = self.next_revision()?;
        let mut cand_doc = self.document.clone();
        let mut cand_hist = self.history.clone();

        let touched =
            match apply_command_to_document(&mut cand_doc, &cmd, &self.config).and_then(|t| {
                cand_hist.push_committed(cmd, &self.config)?;
                Ok(t)
            }) {
                Ok(t) => t,
                Err(err) => {
                    self.record_failure(cand_rev, None, &err);
                    return Err(err);
                }
            };

        self.stage_and_commit(cand_doc, cand_hist, cand_rev, &touched, &[], check)
    }

    pub fn edit_dimension(
        &mut self,
        feature_id: FeatureId,
        dim_name: &str,
        new_value_mm: f64,
    ) -> Result<(), ParametricError> {
        self.edit_dimension_checked(feature_id, dim_name, new_value_mm, |_| Ok(()))
    }

    /// Runs an additional geometry check on the regenerated candidate before
    /// adopting the dimension, its history branch or any evaluation caches.
    /// A rejection preserves the live shape and any available redo steps.
    pub fn edit_dimension_checked(
        &mut self,
        feature_id: FeatureId,
        dim_name: &str,
        new_value_mm: f64,
        check: impl FnOnce(&OcctPartEval) -> Result<(), ParametricError>,
    ) -> Result<(), ParametricError> {
        let cand_rev = self.next_revision()?;
        let old_value_mm = match get_dimension_value(&self.document, feature_id, dim_name) {
            Ok(v) => v,
            Err(err) => {
                self.record_failure(cand_rev, Some(feature_id), &err);
                return Err(err);
            }
        };
        self.apply_command_checked(
            Command::EditDimension {
                feature_id,
                dim_name: dim_name.to_string(),
                old_value_mm,
                new_value_mm,
            },
            check,
        )
    }

    pub fn edit_feature_param(
        &mut self,
        feature_id: FeatureId,
        param_name: &str,
        new_value_mm: f64,
    ) -> Result<(), ParametricError> {
        let cand_rev = self.next_revision()?;
        let old_value_mm = match get_feature_param_value(&self.document, feature_id, param_name) {
            Ok(v) => v,
            Err(err) => {
                self.record_failure(cand_rev, Some(feature_id), &err);
                return Err(err);
            }
        };
        self.apply_command(Command::EditFeatureParam {
            feature_id,
            param_name: param_name.to_string(),
            old_value_mm,
            new_value_mm,
        })
    }

    pub fn undo(&mut self) -> Result<(), ParametricError> {
        let cand_rev = self.next_revision()?;
        let mut cand_doc = self.document.clone();
        let mut cand_hist = self.history.clone();

        let (dirty, removed) = match cand_hist
            .step_undo()
            .cloned()
            .and_then(|cmd| unapply_command_from_document(&mut cand_doc, &cmd, &self.config))
        {
            Ok(res) => res,
            Err(err) => {
                self.record_failure(cand_rev, None, &err);
                return Err(err);
            }
        };

        self.stage_and_commit(cand_doc, cand_hist, cand_rev, &dirty, &removed, |_| Ok(()))
    }

    pub fn redo(&mut self) -> Result<(), ParametricError> {
        let cand_rev = self.next_revision()?;
        let mut cand_doc = self.document.clone();
        let mut cand_hist = self.history.clone();

        let touched = match cand_hist
            .step_redo()
            .cloned()
            .and_then(|cmd| apply_command_to_document(&mut cand_doc, &cmd, &self.config))
        {
            Ok(t) => t,
            Err(err) => {
                self.record_failure(cand_rev, None, &err);
                return Err(err);
            }
        };

        self.stage_and_commit(cand_doc, cand_hist, cand_rev, &touched, &[], |_| Ok(()))
    }

    pub fn regenerate_all(&mut self) -> Result<(), ParametricError> {
        let cand_rev = self.next_revision()?;
        let all_ids: Vec<FeatureId> = self.document.features.iter().map(|f| f.id).collect();
        let cand_doc = self.document.clone();
        let cand_hist = self.history.clone();
        self.stage_and_commit(cand_doc, cand_hist, cand_rev, &all_ids, &[], |_| Ok(()))
    }

    fn stage_and_commit(
        &mut self,
        mut cand_doc: PartDocument,
        cand_hist: CommandHistory,
        cand_rev: u64,
        root_dirty: &[FeatureId],
        removed: &[FeatureId],
        check: impl FnOnce(&OcctPartEval) -> Result<(), ParametricError>,
    ) -> Result<(), ParametricError> {
        if let Err(err) = cand_doc
            .validate(&self.config)
            .and_then(|()| validate_dag(&cand_doc, &self.config))
            .and_then(|()| cand_hist.validate(&self.config))
        {
            self.record_failure(cand_rev, None, &err);
            return Err(err);
        }

        let dirty_set: BTreeSet<FeatureId> = if root_dirty.is_empty() {
            BTreeSet::new()
        } else {
            match dirty_descendants(&cand_doc, root_dirty) {
                Ok(s) => s,
                Err(err) => {
                    self.record_failure(cand_rev, None, &err);
                    return Err(err);
                }
            }
        };

        let inactive = match inactive_features(&cand_doc) {
            Ok(s) => s,
            Err(err) => {
                self.record_failure(cand_rev, None, &err);
                return Err(err);
            }
        };

        let staged = match self.stage_incremental(&cand_doc, &dirty_set, &inactive) {
            Ok(st) => st,
            Err((failing_fid, err)) => {
                self.record_failure(cand_rev, failing_fid, &err);
                return Err(err);
            }
        };
        let StagedRegen {
            eval: cand_eval,
            occt_sketches: cand_sketches,
            metas: cand_metas,
            stats: cand_stats,
        } = staged;

        let mut cand_revs = self.feature_revisions.clone();
        for rem in removed {
            cand_revs.remove(rem);
        }
        for fid in &inactive {
            cand_revs.remove(fid);
        }
        for fid in &cand_stats.evaluated_features {
            cand_revs.insert(*fid, cand_rev);
        }
        for node in &cand_doc.features {
            if !inactive.contains(&node.id) {
                cand_revs.entry(node.id).or_insert(cand_rev);
            }
        }

        cand_doc.revision = cand_rev;
        if let Err(err) = encode_document(&cand_doc, &cand_hist, &self.config) {
            self.record_failure(cand_rev, None, &err);
            return Err(err);
        }

        if let Err(err) = check(&cand_eval) {
            self.record_failure(cand_rev, None, &err);
            return Err(err);
        }

        self.document = cand_doc;
        self.revision = cand_rev;
        self.feature_revisions = cand_revs;
        self.eval = cand_eval;
        self.history = cand_hist;
        self.occt_sketches = cand_sketches;
        self.metas = cand_metas;
        self.last_regen_stats = Some(cand_stats);
        Ok(())
    }

    /// Returns `true` when every cache entry the feature's kind produces is present.
    fn has_cached_result(&self, node: &FeatureNode) -> bool {
        let fid = node.id;
        match &node.kind {
            FeatureKind::Sketch(_) | FeatureKind::ConstrainedSketch(_) => {
                self.occt_sketches.contains_key(&fid)
                    && self.eval.solved_sketches.contains_key(&fid)
            }
            FeatureKind::CircleSketch(_) | FeatureKind::ProfileSketch(_) => {
                self.occt_sketches.contains_key(&fid)
            }
            _ => self.eval.intermediate_shapes.contains_key(&fid) && self.metas.contains_key(&fid),
        }
    }

    /// Builds the candidate evaluation for `cand_doc` reusing cached OCCT results for
    /// every active feature outside the dirty closure. Never mutates `self`.
    fn stage_incremental(
        &self,
        cand_doc: &PartDocument,
        dirty_set: &BTreeSet<FeatureId>,
        inactive: &BTreeSet<FeatureId>,
    ) -> Result<StagedRegen, (Option<FeatureId>, ParametricError)> {
        let full_order = full_evaluation_order(cand_doc).map_err(|e| (None, e))?;

        // Roots that must be rebuilt: explicitly dirty features, plus any active feature
        // whose node differs from the committed document or that has no cached result
        // (newly added, restored from suppression, or re-added by undo).
        let mut roots: Vec<FeatureId> = Vec::new();
        for &fid in &full_order {
            if inactive.contains(&fid) || dirty_set.contains(&fid) {
                continue;
            }
            let node = cand_doc.feature(fid).unwrap();
            let unchanged = self.document.feature(fid).is_some_and(|prev| prev == node);
            if !unchanged || !self.has_cached_result(node) {
                roots.push(fid);
            }
        }
        let mut to_eval: BTreeSet<FeatureId> = dirty_set.clone();
        if !roots.is_empty() {
            to_eval.extend(dirty_descendants(cand_doc, &roots).map_err(|e| (None, e))?);
        }
        to_eval.retain(|fid| !inactive.contains(fid));

        let mut occt_sketches: BTreeMap<FeatureId, SolvedOcctSketch> = BTreeMap::new();
        let mut solved_sketches: BTreeMap<FeatureId, SolvedSketch> = BTreeMap::new();
        let mut shapes: BTreeMap<FeatureId, OcctShape> = BTreeMap::new();
        let mut metas: BTreeMap<FeatureId, SolidMeta> = BTreeMap::new();
        let mut reused: Vec<FeatureId> = Vec::new();

        // Seed candidate caches with clean active entries; removed and inactive
        // features are purged simply by not being copied.
        for &fid in &full_order {
            if inactive.contains(&fid) || to_eval.contains(&fid) {
                continue;
            }
            if let Some(sk) = self.occt_sketches.get(&fid) {
                occt_sketches.insert(fid, sk.clone());
            }
            if let Some(ss) = self.eval.solved_sketches.get(&fid) {
                solved_sketches.insert(fid, ss.clone());
            }
            if let Some(shape) = self.eval.intermediate_shapes.get(&fid) {
                let cloned = shape
                    .try_clone()
                    .map_err(|e| (Some(fid), ParametricError::from(e)))?;
                shapes.insert(fid, cloned);
            }
            if let Some(meta) = self.metas.get(&fid) {
                metas.insert(fid, meta.clone());
            }
            reused.push(fid);
        }

        let order = evaluation_order(cand_doc, &to_eval).map_err(|e| (None, e))?;
        for &fid in &order {
            let node = cand_doc.feature(fid).unwrap();
            eval_feature_node(
                node,
                &self.config,
                &self.brep_config,
                &mut occt_sketches,
                &mut solved_sketches,
                &mut shapes,
                &mut metas,
            )?;
        }

        let eval = finalize_occt_eval(cand_doc, &full_order, shapes, solved_sketches)?;

        let removed_features: Vec<FeatureId> = self
            .document
            .features
            .iter()
            .map(|n| n.id)
            .filter(|fid| cand_doc.feature(*fid).is_none())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        Ok(StagedRegen {
            eval,
            occt_sketches,
            metas,
            stats: OcctRegenStats {
                evaluated_features: order,
                reused_features: reused,
                removed_features,
                inactive_features: inactive.iter().copied().collect(),
            },
        })
    }

    fn record_failure(
        &mut self,
        attempted_revision: u64,
        first_failing_feature: Option<FeatureId>,
        err: &ParametricError,
    ) {
        self.last_failed_proposal = Some(FailedProposal {
            attempted_revision,
            first_failing_feature,
            error_message: err.to_string(),
        });
    }
}

/// Candidate state produced by [`OcctPartSession::stage_incremental`].
struct StagedRegen {
    eval: OcctPartEval,
    occt_sketches: BTreeMap<FeatureId, SolvedOcctSketch>,
    metas: BTreeMap<FeatureId, SolidMeta>,
    stats: OcctRegenStats,
}

/// Evaluates an arbitrary `PartDocument` directly into live OCCT shapes.
pub fn evaluate_document_occt(
    doc: &PartDocument,
    config: &ParametricConfig,
) -> Result<OcctPartEval, ParametricError> {
    let brep_config = config.to_brep_config()?;
    doc.validate(config)?;
    validate_dag(doc, config)?;
    evaluate_document_occt_inner(doc, config, &brep_config).map_err(|(_fid, err)| err)
}

#[derive(Debug, Clone)]
enum SolvedOcctSketch {
    Polygon(SolvedSketch),
    Circle {
        plane_frame: SketchPlaneFrame,
        center_uv: [f64; 2],
        radius_mm: f64,
    },
    Profile {
        plane_frame: SketchPlaneFrame,
        outer: Vec<ProfileSegment2D>,
        holes: Vec<Vec<ProfileSegment2D>>,
    },
}

#[derive(Debug, Clone)]
struct PrismMeta {
    plane: SketchPlaneFrame,
    profile_uv: Vec<[f64; 2]>,
    height_mm: f64,
    direction_sign: i8,
}

#[derive(Debug, Clone)]
struct CylinderMeta {
    plane: SketchPlaneFrame,
    center_uv: [f64; 2],
    radius_mm: f64,
    height_mm: f64,
    direction_sign: i8,
}

type FaceKey = (FeatureId, TopoRole, u32);

#[derive(Debug, Clone, Default)]
struct SolidMeta {
    faces: BTreeMap<FaceKey, SketchPlaneFrame>,
    shared_edge_midpoints: BTreeMap<(FaceKey, FaceKey), [f64; 3]>,
    prisms: BTreeMap<FeatureId, PrismMeta>,
    cylinders: BTreeMap<FeatureId, CylinderMeta>,
}

impl SolidMeta {
    fn inherit_from(&mut self, parent: &Self) {
        for (k, v) in &parent.faces {
            self.faces.insert(*k, *v);
        }
        for (k, v) in &parent.shared_edge_midpoints {
            self.shared_edge_midpoints.insert(*k, *v);
        }
        for (k, v) in &parent.prisms {
            self.prisms.insert(*k, v.clone());
        }
        for (k, v) in &parent.cylinders {
            self.cylinders.insert(*k, v.clone());
        }
    }

    fn insert_shared_edge(&mut self, a: FaceKey, b: FaceKey, midpoint: [f64; 3]) {
        self.shared_edge_midpoints.insert((a, b), midpoint);
        self.shared_edge_midpoints.insert((b, a), midpoint);
    }
}

fn evaluate_document_occt_inner(
    doc: &PartDocument,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<OcctPartEval, (Option<FeatureId>, ParametricError)> {
    evaluate_document_occt_with_caches(doc, config, brep_config).map(|full| full.eval)
}

/// Full from-scratch evaluation that also returns the per-feature OCCT sketch and solid
/// metadata caches used by [`OcctPartSession`] for incremental regeneration.
struct OcctFullEval {
    eval: OcctPartEval,
    occt_sketches: BTreeMap<FeatureId, SolvedOcctSketch>,
    metas: BTreeMap<FeatureId, SolidMeta>,
    evaluated: Vec<FeatureId>,
    inactive: BTreeSet<FeatureId>,
}

fn evaluate_document_occt_with_caches(
    doc: &PartDocument,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<OcctFullEval, (Option<FeatureId>, ParametricError)> {
    let order = full_evaluation_order(doc).map_err(|e| (None, e))?;
    let inactive = inactive_features(doc).map_err(|e| (None, e))?;

    let mut occt_sketches: BTreeMap<FeatureId, SolvedOcctSketch> = BTreeMap::new();
    let mut solved_sketches: BTreeMap<FeatureId, SolvedSketch> = BTreeMap::new();
    let mut shapes: BTreeMap<FeatureId, OcctShape> = BTreeMap::new();
    let mut metas: BTreeMap<FeatureId, SolidMeta> = BTreeMap::new();
    let mut evaluated = Vec::new();

    for &fid in &order {
        if inactive.contains(&fid) {
            continue;
        }
        evaluated.push(fid);
        let node = doc.feature(fid).unwrap();
        eval_feature_node(
            node,
            config,
            brep_config,
            &mut occt_sketches,
            &mut solved_sketches,
            &mut shapes,
            &mut metas,
        )?;
    }

    let eval = finalize_occt_eval(doc, &order, shapes, solved_sketches)?;
    Ok(OcctFullEval {
        eval,
        occt_sketches,
        metas,
        evaluated,
        inactive,
    })
}

/// Picks the last active solid-producing feature in `order` as the final shape and
/// derives mass properties and topology counts from it.
fn finalize_occt_eval(
    doc: &PartDocument,
    order: &[FeatureId],
    shapes: BTreeMap<FeatureId, OcctShape>,
    solved_sketches: BTreeMap<FeatureId, SolvedSketch>,
) -> Result<OcctPartEval, (Option<FeatureId>, ParametricError)> {
    let final_id = order.iter().rev().copied().find(|fid| {
        doc.feature(*fid)
            .is_some_and(|n| n.is_solid_producing() && shapes.contains_key(fid))
    });

    let (final_shape, mass_properties, counts) = if let Some(fid) = final_id {
        let s = shapes
            .get(&fid)
            .unwrap()
            .try_clone()
            .map_err(|e| (Some(fid), ParametricError::from(e)))?;
        let mp = s
            .mass_properties()
            .map_err(|e| (Some(fid), ParametricError::from(e)))?;
        let cnt = s
            .counts()
            .map_err(|e| (Some(fid), ParametricError::from(e)))?;
        (Some(s), Some(mp), Some(cnt))
    } else {
        (None, None, None)
    };

    Ok(OcctPartEval {
        final_shape,
        intermediate_shapes: shapes,
        solved_sketches,
        mass_properties,
        counts,
    })
}

/// Evaluates a single active feature node into the OCCT caches, reading its parents
/// from (and inserting its own results into) the supplied maps.
fn eval_feature_node(
    node: &FeatureNode,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
    occt_sketches: &mut BTreeMap<FeatureId, SolvedOcctSketch>,
    solved_sketches: &mut BTreeMap<FeatureId, SolvedSketch>,
    shapes: &mut BTreeMap<FeatureId, OcctShape>,
    metas: &mut BTreeMap<FeatureId, SolidMeta>,
) -> Result<(), (Option<FeatureId>, ParametricError)> {
    let fid = node.id;
    node.validate(config).map_err(|e| (Some(fid), e))?;

    match &node.kind {
        FeatureKind::Sketch(spec) => {
            let frame = resolve_plane(&spec.plane, metas, fid).map_err(|e| (Some(fid), e))?;
            let solved = solve_sketch_on_frame(spec, frame, config, brep_config)
                .map_err(|e| (Some(fid), e))?;
            solved_sketches.insert(fid, solved.clone());
            occt_sketches.insert(fid, SolvedOcctSketch::Polygon(solved));
        }
        FeatureKind::ConstrainedSketch(spec) => {
            let frame = resolve_plane(&spec.plane, metas, fid).map_err(|e| (Some(fid), e))?;
            let solved = solve_constrained_sketch_on_frame(spec, frame, config, brep_config)
                .map_err(|e| (Some(fid), e))?;
            solved_sketches.insert(fid, solved.clone());
            occt_sketches.insert(fid, SolvedOcctSketch::Polygon(solved));
        }
        FeatureKind::CircleSketch(spec) => {
            let frame = resolve_plane(&spec.plane, metas, fid).map_err(|e| (Some(fid), e))?;
            occt_sketches.insert(
                fid,
                SolvedOcctSketch::Circle {
                    plane_frame: frame,
                    center_uv: [spec.center_u_mm, spec.center_v_mm],
                    radius_mm: spec.radius_mm,
                },
            );
        }
        FeatureKind::ProfileSketch(spec) => {
            let frame = resolve_plane(&spec.plane, metas, fid).map_err(|e| (Some(fid), e))?;
            occt_sketches.insert(
                fid,
                SolvedOcctSketch::Profile {
                    plane_frame: frame,
                    outer: spec.outer.clone(),
                    holes: spec.holes.clone(),
                },
            );
        }
        FeatureKind::Extrude(spec) => {
            let sk = occt_sketches
                .get(&spec.sketch)
                .ok_or_else(|| dangling(fid, spec.sketch))?;

            let (raw_shape, mut meta) = build_extrude_shape(
                fid,
                sk,
                spec.height_mm,
                spec.direction_sign,
                spec.base_solid.is_some(),
            )
            .map_err(|e| (Some(fid), e))?;

            let final_shape = match (&spec.base_solid, &spec.attach_face) {
                (None, None) => raw_shape,
                (Some(base_id), Some(face_ref)) => {
                    let base_shape = shapes.get(base_id).ok_or_else(|| dangling(fid, *base_id))?;
                    let base_meta = metas.get(base_id).ok_or_else(|| dangling(fid, *base_id))?;
                    // Verify the attach face exists on the base solid metadata
                    let _ =
                        resolve_face_frame(base_meta, face_ref, fid).map_err(|e| (Some(fid), e))?;

                    let fused = base_shape
                        .fuse(&raw_shape, false)
                        .map_err(|e| (Some(fid), ParametricError::from(e)))?;
                    meta.inherit_from(base_meta);
                    fused
                }
                _ => {
                    return Err((
                        Some(fid),
                        ParametricError::invalid_input(
                            "extrude",
                            "inconsistent base_solid/attach_face pairing",
                        ),
                    ));
                }
            };

            validate_occt_solid(&final_shape, config).map_err(|e| (Some(fid), e))?;
            shapes.insert(fid, final_shape);
            metas.insert(fid, meta);
        }
        FeatureKind::Revolve(spec) => {
            let sk = occt_sketches
                .get(&spec.sketch)
                .ok_or_else(|| dangling(fid, spec.sketch))?;
            let (shape, meta) =
                build_revolve_shape(fid, sk, spec.axis_origin, spec.axis_dir, spec.angle_deg)
                    .map_err(|e| (Some(fid), e))?;
            validate_occt_solid(&shape, config).map_err(|e| (Some(fid), e))?;
            shapes.insert(fid, shape);
            metas.insert(fid, meta);
        }
        FeatureKind::ExtrudeCut(spec) => {
            let sk = occt_sketches
                .get(&spec.sketch)
                .ok_or_else(|| dangling(fid, spec.sketch))?;
            let target = shapes
                .get(&spec.target_solid)
                .ok_or_else(|| dangling(fid, spec.target_solid))?;
            let target_meta = metas.get(&spec.target_solid).cloned().unwrap_or_default();

            let tool = build_cut_tool_shape(
                sk,
                target,
                spec.depth_mm,
                spec.direction_sign,
                spec.through_all,
            )
            .map_err(|e| (Some(fid), e))?;
            let cut_shape = target
                .cut(&tool, false)
                .map_err(|e| (Some(fid), ParametricError::from(e)))?;
            validate_occt_solid(&cut_shape, config).map_err(|e| (Some(fid), e))?;
            shapes.insert(fid, cut_shape);
            metas.insert(fid, target_meta);
        }
        FeatureKind::Boolean(spec) => {
            let target = shapes
                .get(&spec.target_solid)
                .ok_or_else(|| dangling(fid, spec.target_solid))?;
            let tool = shapes
                .get(&spec.tool_solid)
                .ok_or_else(|| dangling(fid, spec.tool_solid))?;
            let result = match spec.op {
                BooleanOpKind::Fuse => target.fuse(tool, false),
                BooleanOpKind::Cut => target.cut(tool, false),
                BooleanOpKind::Common => target.common(tool, false),
            }
            .map_err(|e| (Some(fid), ParametricError::from(e)))?;
            validate_occt_solid(&result, config).map_err(|e| (Some(fid), e))?;

            let mut meta = metas.get(&spec.target_solid).cloned().unwrap_or_default();
            if spec.op == BooleanOpKind::Fuse
                && let Some(tool_meta) = metas.get(&spec.tool_solid)
            {
                meta.inherit_from(tool_meta);
            }
            shapes.insert(fid, result);
            metas.insert(fid, meta);
        }
        FeatureKind::Hole(spec) => {
            let target = shapes
                .get(&spec.target_solid)
                .ok_or_else(|| dangling(fid, spec.target_solid))?;
            let frame = resolve_plane(&spec.plane, metas, fid).map_err(|e| (Some(fid), e))?;
            let target_meta = metas.get(&spec.target_solid).cloned().unwrap_or_default();

            let mut current = target
                .try_clone()
                .map_err(|e| (Some(fid), ParametricError::from(e)))?;
            for &center_uv in &spec.centers_uv {
                let cyl_sketch = SolvedOcctSketch::Circle {
                    plane_frame: frame,
                    center_uv,
                    radius_mm: spec.radius_mm,
                };
                let tool = build_cut_tool_shape(
                    &cyl_sketch,
                    &current,
                    spec.depth_mm,
                    spec.direction_sign,
                    spec.through_all,
                )
                .map_err(|e| (Some(fid), e))?;
                current = current
                    .cut(&tool, false)
                    .map_err(|e| (Some(fid), ParametricError::from(e)))?;
            }
            validate_occt_solid(&current, config).map_err(|e| (Some(fid), e))?;
            shapes.insert(fid, current);
            metas.insert(fid, target_meta);
        }
        FeatureKind::Fillet(spec) => {
            let target = shapes
                .get(&spec.target_solid)
                .ok_or_else(|| dangling(fid, spec.target_solid))?;
            let target_meta = metas.get(&spec.target_solid).cloned().unwrap_or_default();
            let mid =
                resolve_edge_midpoint(&target_meta, &spec.edge, fid).map_err(|e| (Some(fid), e))?;
            let filleted = target
                .fillet_edge_by_midpoint(mid, 1e-2, spec.radius_mm)
                .map_err(|e| (Some(fid), ParametricError::from(e)))?;
            validate_occt_solid(&filleted, config).map_err(|e| (Some(fid), e))?;
            shapes.insert(fid, filleted);
            metas.insert(fid, target_meta);
        }
        FeatureKind::Chamfer(spec) => {
            let target = shapes
                .get(&spec.target_solid)
                .ok_or_else(|| dangling(fid, spec.target_solid))?;
            let target_meta = metas.get(&spec.target_solid).cloned().unwrap_or_default();
            let mid =
                resolve_edge_midpoint(&target_meta, &spec.edge, fid).map_err(|e| (Some(fid), e))?;
            let chamfered = target
                .chamfer_edge_by_midpoint(mid, 1e-2, spec.distance_mm)
                .map_err(|e| (Some(fid), ParametricError::from(e)))?;
            validate_occt_solid(&chamfered, config).map_err(|e| (Some(fid), e))?;
            shapes.insert(fid, chamfered);
            metas.insert(fid, target_meta);
        }
        FeatureKind::FilletSet(spec) => {
            let target = shapes
                .get(&spec.target_solid)
                .ok_or_else(|| dangling(fid, spec.target_solid))?;
            let target_meta = metas.get(&spec.target_solid).cloned().unwrap_or_default();
            let filleted =
                apply_fillet_set(target, &target_meta, spec, fid).map_err(|e| (Some(fid), e))?;
            validate_occt_solid(&filleted, config).map_err(|e| (Some(fid), e))?;
            shapes.insert(fid, filleted);
            metas.insert(fid, target_meta);
        }
    }
    Ok(())
}

fn dangling(fid: FeatureId, missing_parent: FeatureId) -> (Option<FeatureId>, ParametricError) {
    (
        Some(fid),
        ParametricError::DanglingDependency {
            feature_id: fid.0,
            missing_parent: missing_parent.0,
        },
    )
}

fn inactive_features(doc: &PartDocument) -> Result<BTreeSet<FeatureId>, ParametricError> {
    if doc.suppressed.is_empty() {
        return Ok(BTreeSet::new());
    }
    let roots: Vec<_> = doc.suppressed.iter().copied().collect();
    dirty_descendants(doc, &roots)
}

fn validate_occt_solid(
    shape: &OcctShape,
    config: &ParametricConfig,
) -> Result<(), ParametricError> {
    if !shape.is_valid()? {
        return Err(ParametricError::geometry(
            "OCCT BRepCheck_Analyzer reported invalid solid",
        ));
    }
    let counts = shape.counts()?;
    if !counts.is_closed_solid || counts.solids == 0 {
        return Err(ParametricError::geometry(format!(
            "OCCT shape is not a closed solid (solids={}, is_closed_solid={})",
            counts.solids, counts.is_closed_solid
        )));
    }
    let mp = shape.mass_properties()?;
    if !mp.volume_mm3.is_finite()
        || !mp.surface_area_mm2.is_finite()
        || mp.volume_mm3 <= 0.0
        || mp.surface_area_mm2 <= 0.0
    {
        return Err(ParametricError::geometry(format!(
            "invalid OCCT solid mass properties: vol={}, area={}",
            mp.volume_mm3, mp.surface_area_mm2
        )));
    }
    for c in mp.bbox_min.into_iter().chain(mp.bbox_max) {
        let _ = config.validate_coord(c, "occt_solid.bounds")?;
    }
    Ok(())
}

fn resolve_plane(
    plane: &SketchPlane,
    metas: &BTreeMap<FeatureId, SolidMeta>,
    requester: FeatureId,
) -> Result<SketchPlaneFrame, ParametricError> {
    match plane {
        SketchPlane::XY => Ok(SketchPlaneFrame::xy()),
        SketchPlane::XZ => Ok(SketchPlaneFrame::xz()),
        SketchPlane::YZ => Ok(SketchPlaneFrame::yz()),
        SketchPlane::OnParentFace { parent, face } => {
            let meta = metas
                .get(parent)
                .ok_or(ParametricError::DanglingDependency {
                    feature_id: requester.0,
                    missing_parent: parent.0,
                })?;
            resolve_face_frame(meta, face, requester)
        }
    }
}

fn resolve_face_frame(
    meta: &SolidMeta,
    sem_ref: &SemanticRef,
    requester: FeatureId,
) -> Result<SketchPlaneFrame, ParametricError> {
    let SemanticRef::FaceByProvenance {
        owner_feature,
        role,
        local_id,
    } = sem_ref
    else {
        return Err(ParametricError::invalid_input(
            "semantic_face",
            format!("expected FaceByProvenance, got {}", sem_ref.describe()),
        ));
    };
    meta.faces
        .get(&(*owner_feature, *role, *local_id))
        .copied()
        .ok_or_else(|| ParametricError::missing_reference(requester.0, sem_ref.describe()))
}

fn resolve_edge_midpoint(
    meta: &SolidMeta,
    sem_ref: &SemanticRef,
    requester: FeatureId,
) -> Result<[f64; 3], ParametricError> {
    match sem_ref {
        SemanticRef::EdgeBySharedFaces { face_a, face_b, .. } => {
            let ka = face_key_from_ref(face_a)?;
            let kb = face_key_from_ref(face_b)?;
            meta.shared_edge_midpoints
                .get(&(ka, kb))
                .copied()
                .ok_or_else(|| ParametricError::missing_reference(requester.0, sem_ref.describe()))
        }
        _ => Err(ParametricError::missing_reference(
            requester.0,
            sem_ref.describe(),
        )),
    }
}

fn face_key_from_ref(sem_ref: &SemanticRef) -> Result<FaceKey, ParametricError> {
    match sem_ref {
        SemanticRef::FaceByProvenance {
            owner_feature,
            role,
            local_id,
        } => Ok((*owner_feature, *role, *local_id)),
        _ => Err(ParametricError::invalid_input(
            "semantic_face",
            format!("expected FaceByProvenance, got {}", sem_ref.describe()),
        )),
    }
}

fn frame_to_occt_plane(frame: &SketchPlaneFrame) -> Result<OcctPlane, ParametricError> {
    OcctPlane::new(frame.origin, frame.normal, frame.x_axis).map_err(ParametricError::from)
}

fn convert_profile_segments(
    segs: &[ProfileSegment2D],
) -> Result<OcctProfileLoop2D, ParametricError> {
    let mut converted = Vec::with_capacity(segs.len());
    for seg in segs {
        match seg {
            ProfileSegment2D::Line { start, end } => {
                converted.push(OcctProfileSegment2D::Line {
                    start: *start,
                    end: *end,
                });
            }
            ProfileSegment2D::Arc3Pt { start, mid, end } => {
                converted.push(OcctProfileSegment2D::Arc3Pt {
                    start: *start,
                    mid: *mid,
                    end: *end,
                });
            }
            ProfileSegment2D::Circle { center, radius_mm } => {
                converted.push(OcctProfileSegment2D::Circle {
                    center: *center,
                    radius: *radius_mm,
                });
            }
        }
    }
    OcctProfileLoop2D::from_segments(converted).map_err(ParametricError::from)
}

fn build_extrude_shape(
    fid: FeatureId,
    sketch: &SolvedOcctSketch,
    height_mm: f64,
    direction_sign: i8,
    is_boss: bool,
) -> Result<(OcctShape, SolidMeta), ParametricError> {
    let mut meta = SolidMeta::default();
    let sign = f64::from(direction_sign);

    match sketch {
        SolvedOcctSketch::Polygon(solved) => {
            let frame = solved.plane_frame;
            let ext_dir = scale3(frame.normal, sign);
            let ext_vec = scale3(ext_dir, height_mm);
            let plane = frame_to_occt_plane(&frame)?;
            let profile =
                OcctProfile2D::new(plane, OcctProfileLoop2D::polygon(&solved.profile_ccw)?);
            let shape = OcctShape::prism_profile(&profile, ext_vec)?;

            register_cap_frames(&mut meta, fid, frame, ext_dir, ext_vec, is_boss);
            let n = solved.profile_ccw.len();
            for i in 0..n {
                let next_i = (i + 1) % n;
                let v_shared = solved.profile_ccw[next_i];
                let mid_3d = add3(plane_to_3d(&frame, v_shared), scale3(ext_vec, 0.5));
                let role_a = if is_boss {
                    TopoRole::BossWall(i as u32)
                } else {
                    TopoRole::SideWall(i as u32)
                };
                let role_b = if is_boss {
                    TopoRole::BossWall(next_i as u32)
                } else {
                    TopoRole::SideWall(next_i as u32)
                };
                meta.insert_shared_edge(
                    (fid, role_a, i as u32),
                    (fid, role_b, next_i as u32),
                    mid_3d,
                );
            }
            meta.prisms.insert(
                fid,
                PrismMeta {
                    plane: frame,
                    profile_uv: solved.profile_ccw.clone(),
                    height_mm,
                    direction_sign,
                },
            );
            Ok((shape, meta))
        }
        SolvedOcctSketch::Circle {
            plane_frame,
            center_uv,
            radius_mm,
        } => {
            let frame = *plane_frame;
            let ext_dir = scale3(frame.normal, sign);
            let ext_vec = scale3(ext_dir, height_mm);
            let base_3d = plane_to_3d(&frame, *center_uv);
            let shape = OcctShape::cylinder_mm(base_3d, ext_dir, *radius_mm, height_mm)?;

            register_cap_frames(&mut meta, fid, frame, ext_dir, ext_vec, is_boss);
            meta.cylinders.insert(
                fid,
                CylinderMeta {
                    plane: frame,
                    center_uv: *center_uv,
                    radius_mm: *radius_mm,
                    height_mm,
                    direction_sign,
                },
            );
            Ok((shape, meta))
        }
        SolvedOcctSketch::Profile {
            plane_frame,
            outer,
            holes,
        } => {
            let frame = *plane_frame;
            let ext_dir = scale3(frame.normal, sign);
            let ext_vec = scale3(ext_dir, height_mm);
            let plane = frame_to_occt_plane(&frame)?;
            let outer_loop = convert_profile_segments(outer)?;
            let mut hole_loops = Vec::with_capacity(holes.len());
            for hole in holes {
                hole_loops.push(convert_profile_segments(hole)?);
            }
            let profile = OcctProfile2D::with_holes(plane, outer_loop, hole_loops);
            let shape = OcctShape::prism_profile(&profile, ext_vec)?;

            register_cap_frames(&mut meta, fid, frame, ext_dir, ext_vec, is_boss);
            Ok((shape, meta))
        }
    }
}

fn register_cap_frames(
    meta: &mut SolidMeta,
    fid: FeatureId,
    frame: SketchPlaneFrame,
    ext_dir: [f64; 3],
    ext_vec: [f64; 3],
    is_boss: bool,
) {
    let cap_end = SketchPlaneFrame {
        origin: add3(frame.origin, ext_vec),
        x_axis: frame.x_axis,
        y_axis: cross3(ext_dir, frame.x_axis),
        normal: ext_dir,
    };
    let start_n = scale3(ext_dir, -1.0);
    let cap_start = SketchPlaneFrame {
        origin: frame.origin,
        x_axis: frame.x_axis,
        y_axis: cross3(start_n, frame.x_axis),
        normal: start_n,
    };
    meta.faces.insert((fid, TopoRole::CapStart, 0), cap_start);
    meta.faces.insert((fid, TopoRole::CapEnd, 0), cap_end);
    if is_boss {
        meta.faces.insert((fid, TopoRole::BossTop, 0), cap_end);
    }
}

fn build_revolve_shape(
    fid: FeatureId,
    sketch: &SolvedOcctSketch,
    axis_origin_2d: [f64; 2],
    axis_dir_2d: [f64; 2],
    angle_deg: f64,
) -> Result<(OcctShape, SolidMeta), ParametricError> {
    let SolvedOcctSketch::Polygon(solved) = sketch else {
        return Err(ParametricError::invalid_input(
            "revolve.sketch",
            "Revolve requires a polygon Sketch profile",
        ));
    };

    let ax_len = (axis_dir_2d[0].powi(2) + axis_dir_2d[1].powi(2)).sqrt();
    if ax_len <= 1e-12 {
        return Err(ParametricError::invalid_input(
            "revolve.axis_dir",
            "zero-length revolution axis direction",
        ));
    }
    let d = [axis_dir_2d[0] / ax_len, axis_dir_2d[1] / ax_len];
    let n_perp = [d[1], -d[0]];

    let mut sign_choice: f64 = 0.0;
    let mut rz_pts = Vec::with_capacity(solved.profile_ccw.len());
    let mut z_min = f64::INFINITY;
    let mut z_max = f64::NEG_INFINITY;
    for &p in &solved.profile_ccw {
        let rel = [p[0] - axis_origin_2d[0], p[1] - axis_origin_2d[1]];
        let z_ax = rel[0] * d[0] + rel[1] * d[1];
        let r_signed = rel[0] * n_perp[0] + rel[1] * n_perp[1];
        if r_signed.abs() > 1e-12 {
            if sign_choice == 0.0 {
                sign_choice = r_signed.signum();
            } else if r_signed.signum() != sign_choice {
                return Err(ParametricError::invalid_input(
                    "revolve.profile",
                    "revolve profile crosses the revolution axis",
                ));
            }
        }
        let r = if r_signed.abs() <= 1e-12 {
            0.0
        } else {
            r_signed.abs()
        };
        z_min = z_min.min(z_ax);
        z_max = z_max.max(z_ax);
        rz_pts.push([r, z_ax]);
    }

    let profile = OcctProfile2D::new(OcctPlane::xz(), OcctProfileLoop2D::polygon(&rz_pts)?);
    let shape = OcctShape::revol_profile(
        &profile,
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
        angle_deg.to_radians(),
    )?;

    let mut meta = SolidMeta::default();
    meta.faces.insert(
        (fid, TopoRole::CapStart, 0),
        SketchPlaneFrame {
            origin: [0.0, 0.0, z_min],
            x_axis: [1.0, 0.0, 0.0],
            y_axis: [0.0, -1.0, 0.0],
            normal: [0.0, 0.0, -1.0],
        },
    );
    meta.faces.insert(
        (fid, TopoRole::CapEnd, 0),
        SketchPlaneFrame {
            origin: [0.0, 0.0, z_max],
            x_axis: [1.0, 0.0, 0.0],
            y_axis: [0.0, 1.0, 0.0],
            normal: [0.0, 0.0, 1.0],
        },
    );
    Ok((shape, meta))
}

fn build_cut_tool_shape(
    sketch: &SolvedOcctSketch,
    target: &OcctShape,
    depth_mm: f64,
    direction_sign: i8,
    through_all: bool,
) -> Result<OcctShape, ParametricError> {
    let frame = match sketch {
        SolvedOcctSketch::Polygon(s) => s.plane_frame,
        SolvedOcctSketch::Circle { plane_frame, .. } => *plane_frame,
        SolvedOcctSketch::Profile { plane_frame, .. } => *plane_frame,
    };
    let cut_dir = scale3(frame.normal, f64::from(direction_sign));
    let (start_t, end_t) = if through_all {
        let mp = target.mass_properties()?;
        let mut min_t = f64::INFINITY;
        let mut max_t = f64::NEG_INFINITY;
        for &x in &[mp.bbox_min[0], mp.bbox_max[0]] {
            for &y in &[mp.bbox_min[1], mp.bbox_max[1]] {
                for &z in &[mp.bbox_min[2], mp.bbox_max[2]] {
                    let t = dot3(sub3([x, y, z], frame.origin), cut_dir);
                    min_t = min_t.min(t);
                    max_t = max_t.max(t);
                }
            }
        }
        (min_t.min(0.0) - 5.0, max_t.max(0.0) + 5.0)
    } else {
        // Start slightly proud (-0.05 mm) of the sketch face to avoid coplanar boolean tangency
        // while keeping the exact blind cut depth `depth_mm` inside the solid.
        (-0.05, depth_mm)
    };
    let span = end_t - start_t;
    if !span.is_finite() || span <= 0.0 {
        return Err(ParametricError::geometry(
            "computed cut span must be positive and finite",
        ));
    }

    let shifted_frame = SketchPlaneFrame {
        origin: add3(frame.origin, scale3(cut_dir, start_t)),
        ..frame
    };
    let ext_vec = scale3(cut_dir, span);

    match sketch {
        SolvedOcctSketch::Polygon(s) => {
            let plane = frame_to_occt_plane(&shifted_frame)?;
            let profile = OcctProfile2D::new(plane, OcctProfileLoop2D::polygon(&s.profile_ccw)?);
            OcctShape::prism_profile(&profile, ext_vec).map_err(ParametricError::from)
        }
        SolvedOcctSketch::Circle {
            center_uv,
            radius_mm,
            ..
        } => {
            let origin_3d = plane_to_3d(&shifted_frame, *center_uv);
            OcctShape::cylinder_mm(origin_3d, cut_dir, *radius_mm, span)
                .map_err(ParametricError::from)
        }
        SolvedOcctSketch::Profile { outer, holes, .. } => {
            let plane = frame_to_occt_plane(&shifted_frame)?;
            let outer_loop = convert_profile_segments(outer)?;
            let mut hole_loops = Vec::with_capacity(holes.len());
            for hole in holes {
                hole_loops.push(convert_profile_segments(hole)?);
            }
            let profile = OcctProfile2D::with_holes(plane, outer_loop, hole_loops);
            OcctShape::prism_profile(&profile, ext_vec).map_err(ParametricError::from)
        }
    }
}

fn apply_fillet_set(
    target: &OcctShape,
    meta: &SolidMeta,
    spec: &FilletSetSpec,
    requester: FeatureId,
) -> Result<OcctShape, ParametricError> {
    match &spec.selector {
        EdgeSelector::AllEdges => target
            .fillet_all_edges(spec.radius_mm)
            .map_err(ParametricError::from),
        EdgeSelector::NearPoint { point_mm, tol_mm } => target
            .fillet_edge_by_midpoint(*point_mm, *tol_mm, spec.radius_mm)
            .map_err(ParametricError::from),
        EdgeSelector::CircularJunction {
            cylinder_feature,
            end,
        } => {
            let cyl = meta.cylinders.get(cylinder_feature).ok_or_else(|| {
                ParametricError::missing_reference(
                    requester.0,
                    format!("cylinder_feature({})", cylinder_feature.0),
                )
            })?;
            let base_3d = plane_to_3d(&cyl.plane, cyl.center_uv);
            let axis = scale3(cyl.plane.normal, f64::from(cyl.direction_sign));
            let target_center = match end {
                CylinderEnd::Start => base_3d,
                CylinderEnd::End => add3(base_3d, scale3(axis, cyl.height_mm)),
            };

            let edges = target.inspect_edges(0.05)?;
            let mut matched_ids = Vec::new();
            for edge in &edges {
                if edge.is_seam {
                    continue;
                }
                if let OcctEdgeCurve::Circle { center, radius, .. } = &edge.curve
                    && dist3(*center, target_center) <= 1e-2
                    && (*radius - cyl.radius_mm).abs() <= 1e-2
                {
                    matched_ids.push(edge.edge_id);
                }
            }
            if matched_ids.is_empty() {
                return Err(ParametricError::missing_reference(
                    requester.0,
                    format!(
                        "CircularJunction(cyl={}, end={end:?}, center={target_center:?}, r={})",
                        cylinder_feature.0, cyl.radius_mm
                    ),
                ));
            }
            target
                .fillet_edges_by_indices(&matched_ids, spec.radius_mm)
                .map_err(ParametricError::from)
        }
        EdgeSelector::PrismSideEdges { prism_feature } => {
            let pr = meta.prisms.get(prism_feature).ok_or_else(|| {
                ParametricError::missing_reference(
                    requester.0,
                    format!("prism_feature({})", prism_feature.0),
                )
            })?;
            let ext_dir = scale3(pr.plane.normal, f64::from(pr.direction_sign));
            let half_ext = scale3(ext_dir, 0.5 * pr.height_mm);
            let expected_mids: Vec<[f64; 3]> = pr
                .profile_uv
                .iter()
                .map(|&uv| add3(plane_to_3d(&pr.plane, uv), half_ext))
                .collect();

            let edges = target.inspect_edges(0.05)?;
            let mut matched_ids = Vec::new();
            for expected in &expected_mids {
                if let Some(edge) = edges
                    .iter()
                    .find(|e| !e.is_seam && dist3(e.midpoint, *expected) <= 1e-2)
                {
                    matched_ids.push(edge.edge_id);
                }
            }
            if matched_ids.is_empty() {
                return Err(ParametricError::missing_reference(
                    requester.0,
                    format!("PrismSideEdges(prism={})", prism_feature.0),
                ));
            }
            target
                .fillet_edges_by_indices(&matched_ids, spec.radius_mm)
                .map_err(ParametricError::from)
        }
    }
}

fn plane_to_3d(frame: &SketchPlaneFrame, uv: [f64; 2]) -> [f64; 3] {
    [
        frame.origin[0] + uv[0] * frame.x_axis[0] + uv[1] * frame.y_axis[0],
        frame.origin[1] + uv[0] * frame.x_axis[1] + uv[1] * frame.y_axis[1],
        frame.origin[2] + uv[0] * frame.x_axis[2] + uv[1] * frame.y_axis[2],
    ]
}

fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale3(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    let d = sub3(a, b);
    dot3(d, d).sqrt()
}
