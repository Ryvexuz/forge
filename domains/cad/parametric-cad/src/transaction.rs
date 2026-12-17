use std::collections::{BTreeMap, BTreeSet};

use brep_kernel::brep::Solid;
use brep_kernel::config::BrepConfig;

use crate::codec::{decode_document, encode_document};
use crate::features::{FeatureOutput, SolvedSketch, execute_feature};
use crate::history::{
    Command, CommandHistory, apply_command_to_document, get_dimension_value,
    get_feature_param_value, unapply_command_from_document,
};
use crate::model::{FeatureId, PartDocument};
use crate::schedule::{dirty_descendants, evaluation_order, full_evaluation_order, validate_dag};
use crate::settings::{ParametricConfig, ParametricError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedProposal {
    pub attempted_revision: u64,
    pub first_failing_feature: Option<FeatureId>,
    pub error_message: String,
}

#[derive(Debug, Clone)]
pub struct PartSession {
    config: ParametricConfig,
    brep_config: BrepConfig,
    document: PartDocument,
    revision: u64,
    feature_revisions: BTreeMap<FeatureId, u64>,
    solved_sketches: BTreeMap<FeatureId, SolvedSketch>,
    intermediate_solids: BTreeMap<FeatureId, Solid>,
    final_solid: Option<Solid>,
    history: CommandHistory,
    last_failed_proposal: Option<FailedProposal>,
}

impl PartSession {
    pub fn new(config: ParametricConfig) -> Result<Self, ParametricError> {
        let brep_config = config.to_brep_config()?;
        Ok(Self {
            config,
            brep_config,
            document: PartDocument::new(),
            revision: 0,
            feature_revisions: BTreeMap::new(),
            solved_sketches: BTreeMap::new(),
            intermediate_solids: BTreeMap::new(),
            final_solid: None,
            history: CommandHistory::new(),
            last_failed_proposal: None,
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
        let mut session = Self {
            config,
            brep_config,
            document: doc,
            revision: rev,
            feature_revisions: BTreeMap::new(),
            solved_sketches: BTreeMap::new(),
            intermediate_solids: BTreeMap::new(),
            final_solid: None,
            history,
            last_failed_proposal: None,
        };
        session.rebuild_initial(rev)?;
        Ok(session)
    }

    pub fn load_from_str(encoded: &str, config: ParametricConfig) -> Result<Self, ParametricError> {
        let (doc, history) = decode_document(encoded, &config)?;
        Self::from_document(doc, history, config)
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

    pub fn solved_sketches(&self) -> &BTreeMap<FeatureId, SolvedSketch> {
        &self.solved_sketches
    }

    pub fn intermediate_solids(&self) -> &BTreeMap<FeatureId, Solid> {
        &self.intermediate_solids
    }

    pub fn solid(&self, id: FeatureId) -> Option<&Solid> {
        self.intermediate_solids.get(&id)
    }

    pub fn final_solid(&self) -> Option<&Solid> {
        self.final_solid.as_ref()
    }

    /// Evaluates this session's current `PartDocument` into a live OCCT B-rep.
    pub fn evaluate_occt(&self) -> Result<crate::occt::OcctPartEval, ParametricError> {
        crate::occt::evaluate_document_occt(&self.document, &self.config)
    }

    pub fn history(&self) -> &CommandHistory {
        &self.history
    }

    pub fn last_failed_proposal(&self) -> Option<&FailedProposal> {
        self.last_failed_proposal.as_ref()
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

    /// A suppressed feature and its dependents produce no geometry or cached revisions.
    /// Restoring a root regenerates its active descendants before committing anything.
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

        self.stage_and_commit(cand_doc, cand_hist, cand_rev, &touched, &[])
    }

    pub fn edit_dimension(
        &mut self,
        feature_id: FeatureId,
        dim_name: &str,
        new_value_mm: f64,
    ) -> Result<(), ParametricError> {
        let cand_rev = self.next_revision()?;
        let old_value_mm = match get_dimension_value(&self.document, feature_id, dim_name) {
            Ok(v) => v,
            Err(err) => {
                self.record_failure(cand_rev, Some(feature_id), &err);
                return Err(err);
            }
        };
        self.apply_command(Command::EditDimension {
            feature_id,
            dim_name: dim_name.to_string(),
            old_value_mm,
            new_value_mm,
        })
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

        self.stage_and_commit(cand_doc, cand_hist, cand_rev, &dirty, &removed)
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

        self.stage_and_commit(cand_doc, cand_hist, cand_rev, &touched, &[])
    }

    pub fn regenerate_all(&mut self) -> Result<(), ParametricError> {
        let cand_rev = self.next_revision()?;
        let all_ids: Vec<FeatureId> = self.document.features.iter().map(|f| f.id).collect();
        let cand_doc = self.document.clone();
        let cand_hist = self.history.clone();
        self.stage_and_commit(cand_doc, cand_hist, cand_rev, &all_ids, &[])
    }

    fn rebuild_initial(&mut self, rev: u64) -> Result<(), ParametricError> {
        let order = full_evaluation_order(&self.document)?;
        let mut sketches = BTreeMap::new();
        let mut solids = BTreeMap::new();
        let mut revs = BTreeMap::new();

        let inactive = inactive_features(&self.document)?;
        for fid in &order {
            if inactive.contains(fid) {
                continue;
            }
            let node = self.document.feature(*fid).unwrap();
            let out = execute_feature(node, &sketches, &solids, &self.config, &self.brep_config)?;
            match out {
                FeatureOutput::Sketch(s) => {
                    sketches.insert(*fid, s);
                }
                FeatureOutput::Solid(solid) => {
                    solids.insert(*fid, solid);
                }
            }
            revs.insert(*fid, rev);
        }

        let final_solid = find_final_solid(&self.document, &order, &solids);
        let _ = encode_document(&self.document, &self.history, &self.config)?;

        self.solved_sketches = sketches;
        self.intermediate_solids = solids;
        self.feature_revisions = revs;
        self.final_solid = final_solid;
        Ok(())
    }

    fn stage_and_commit(
        &mut self,
        mut cand_doc: PartDocument,
        cand_hist: CommandHistory,
        cand_rev: u64,
        root_dirty: &[FeatureId],
        removed: &[FeatureId],
    ) -> Result<(), ParametricError> {
        if let Err(err) = cand_doc
            .validate(&self.config)
            .and_then(|()| validate_dag(&cand_doc, &self.config))
            .and_then(|()| cand_hist.validate(&self.config))
        {
            self.record_failure(cand_rev, None, &err);
            return Err(err);
        }

        let mut cand_sketches = self.solved_sketches.clone();
        let mut cand_solids = self.intermediate_solids.clone();
        let mut cand_revs = self.feature_revisions.clone();

        for rem in removed {
            cand_sketches.remove(rem);
            cand_solids.remove(rem);
            cand_revs.remove(rem);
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

        let eval_order = match evaluation_order(&cand_doc, &dirty_set) {
            Ok(o) => o,
            Err(err) => {
                self.record_failure(cand_rev, None, &err);
                return Err(err);
            }
        };

        let inactive = inactive_features(&cand_doc)?;
        for fid in &eval_order {
            if inactive.contains(fid) {
                cand_sketches.remove(fid);
                cand_solids.remove(fid);
                cand_revs.remove(fid);
                continue;
            }
            let node = cand_doc.feature(*fid).unwrap();
            match execute_feature(
                node,
                &cand_sketches,
                &cand_solids,
                &self.config,
                &self.brep_config,
            ) {
                Ok(FeatureOutput::Sketch(s)) => {
                    cand_solids.remove(fid);
                    cand_sketches.insert(*fid, s);
                    cand_revs.insert(*fid, cand_rev);
                }
                Ok(FeatureOutput::Solid(solid)) => {
                    cand_sketches.remove(fid);
                    cand_solids.insert(*fid, solid);
                    cand_revs.insert(*fid, cand_rev);
                }
                Err(err) => {
                    self.record_failure(cand_rev, Some(*fid), &err);
                    return Err(err);
                }
            }
        }

        let full_order = match full_evaluation_order(&cand_doc) {
            Ok(o) => o,
            Err(err) => {
                self.record_failure(cand_rev, None, &err);
                return Err(err);
            }
        };
        let cand_final = find_final_solid(&cand_doc, &full_order, &cand_solids);
        cand_doc.revision = cand_rev;

        if let Err(err) = encode_document(&cand_doc, &cand_hist, &self.config) {
            self.record_failure(cand_rev, None, &err);
            return Err(err);
        }

        // Atomic commit: all validations and canonical encoding succeeded
        self.document = cand_doc;
        self.revision = cand_rev;
        self.feature_revisions = cand_revs;
        self.solved_sketches = cand_sketches;
        self.intermediate_solids = cand_solids;
        self.final_solid = cand_final;
        self.history = cand_hist;
        Ok(())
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

fn inactive_features(doc: &PartDocument) -> Result<BTreeSet<FeatureId>, ParametricError> {
    if doc.suppressed.is_empty() {
        return Ok(BTreeSet::new());
    }
    let roots: Vec<_> = doc.suppressed.iter().copied().collect();
    dirty_descendants(doc, &roots)
}

fn find_final_solid(
    doc: &PartDocument,
    full_order: &[FeatureId],
    solids: &BTreeMap<FeatureId, Solid>,
) -> Option<Solid> {
    for &fid in full_order.iter().rev() {
        if let Some(node) = doc.feature(fid)
            && node.is_solid_producing()
            && let Some(solid) = solids.get(&fid)
        {
            return Some(solid.clone());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ChamferSpec, DimensionAxis, ExtrudeSpec, FeatureKind, FeatureNode, FilletSpec, RevolveSpec,
        SemanticRef, SketchConstraint, SketchPlane, SketchPoint, SketchSegment, SketchSpec,
    };
    use brep_kernel::brep::TopoRole;
    use std::f64::consts::PI;
    use std::path::PathBuf;

    fn test_config() -> ParametricConfig {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        ParametricConfig::load_from_crate_dir(&crate_dir).unwrap()
    }

    fn build_mixed_part_commands(r2: f64) -> Vec<Command> {
        let r1 = 30.0;
        let h1 = 10.0;
        let h2 = 12.0;

        let f1 = FeatureNode {
            id: FeatureId(1),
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
                        x: r1,
                        y: 0.0,
                    },
                    SketchPoint {
                        id: 2,
                        x: r1,
                        y: h1,
                    },
                    SketchPoint {
                        id: 3,
                        x: r2,
                        y: h1,
                    },
                    SketchPoint {
                        id: 4,
                        x: r2,
                        y: h1 + h2,
                    },
                    SketchPoint {
                        id: 5,
                        x: 0.0,
                        y: h1 + h2,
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
                        end: 4,
                    },
                    SketchSegment {
                        id: 4,
                        start: 4,
                        end: 5,
                    },
                    SketchSegment {
                        id: 5,
                        start: 5,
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
                        name: "R1".into(),
                        p1: 0,
                        p2: 1,
                        axis: DimensionAxis::X,
                        value_mm: r1,
                    },
                    SketchConstraint::Vertical { p1: 1, p2: 2 },
                    SketchConstraint::NamedDimension {
                        name: "H1".into(),
                        p1: 1,
                        p2: 2,
                        axis: DimensionAxis::Y,
                        value_mm: h1,
                    },
                    SketchConstraint::Horizontal { p1: 2, p2: 3 },
                    SketchConstraint::NamedDimension {
                        name: "R2".into(),
                        p1: 0,
                        p2: 3,
                        axis: DimensionAxis::X,
                        value_mm: r2,
                    },
                    SketchConstraint::Vertical { p1: 3, p2: 4 },
                    SketchConstraint::NamedDimension {
                        name: "H2".into(),
                        p1: 3,
                        p2: 4,
                        axis: DimensionAxis::Y,
                        value_mm: h2,
                    },
                    SketchConstraint::Horizontal { p1: 4, p2: 5 },
                    SketchConstraint::Vertical { p1: 0, p2: 5 },
                ],
            }),
        };

        let f2 = FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Revolve(RevolveSpec {
                sketch: FeatureId(1),
                axis_origin: [0.0, 0.0],
                axis_dir: [0.0, 1.0],
                angle_deg: 360.0,
            }),
        };

        let f3 = FeatureNode {
            id: FeatureId(3),
            kind: FeatureKind::Sketch(SketchSpec {
                plane: SketchPlane::OnParentFace {
                    parent: FeatureId(2),
                    face: SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(2),
                        role: TopoRole::CapEnd,
                        local_id: 0,
                    },
                },
                points: vec![
                    SketchPoint {
                        id: 0,
                        x: -7.0,
                        y: -6.0,
                    },
                    SketchPoint {
                        id: 1,
                        x: 7.0,
                        y: -6.0,
                    },
                    SketchPoint {
                        id: 2,
                        x: 7.0,
                        y: 6.0,
                    },
                    SketchPoint {
                        id: 3,
                        x: -7.0,
                        y: 6.0,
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
                        x: -7.0,
                        y: -6.0,
                    },
                    SketchConstraint::Horizontal { p1: 0, p2: 1 },
                    SketchConstraint::NamedDimension {
                        name: "boss_w".into(),
                        p1: 0,
                        p2: 1,
                        axis: DimensionAxis::X,
                        value_mm: 14.0,
                    },
                    SketchConstraint::Vertical { p1: 1, p2: 2 },
                    SketchConstraint::NamedDimension {
                        name: "boss_d".into(),
                        p1: 1,
                        p2: 2,
                        axis: DimensionAxis::Y,
                        value_mm: 12.0,
                    },
                    SketchConstraint::Horizontal { p1: 3, p2: 2 },
                    SketchConstraint::Vertical { p1: 0, p2: 3 },
                ],
            }),
        };

        let f4 = FeatureNode {
            id: FeatureId(4),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(3),
                base_solid: Some(FeatureId(2)),
                attach_face: Some(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(2),
                    role: TopoRole::CapEnd,
                    local_id: 0,
                }),
                height_mm: 10.0,
                height_dim_name: Some("boss_h".into()),
                direction_sign: 1,
            }),
        };

        let f5 = FeatureNode {
            id: FeatureId(5),
            kind: FeatureKind::Fillet(FilletSpec {
                target_solid: FeatureId(4),
                edge: SemanticRef::EdgeBySharedFaces {
                    face_a: Box::new(SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(4),
                        role: TopoRole::BossWall(0),
                        local_id: 0,
                    }),
                    face_b: Box::new(SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(4),
                        role: TopoRole::BossWall(1),
                        local_id: 1,
                    }),
                    tag: None,
                },
                radius_mm: 2.0,
            }),
        };

        let f6 = FeatureNode {
            id: FeatureId(6),
            kind: FeatureKind::Chamfer(ChamferSpec {
                target_solid: FeatureId(5),
                edge: SemanticRef::EdgeBySharedFaces {
                    face_a: Box::new(SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(4),
                        role: TopoRole::BossWall(2),
                        local_id: 2,
                    }),
                    face_b: Box::new(SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(4),
                        role: TopoRole::BossWall(3),
                        local_id: 3,
                    }),
                    tag: None,
                },
                distance_mm: 1.5,
            }),
        };

        vec![
            Command::AddFeature(f1),
            Command::AddFeature(f2),
            Command::AddFeature(f3),
            Command::AddFeature(f4),
            Command::AddFeature(f5),
            Command::AddFeature(f6),
        ]
    }

    fn mixed_analytic(r2: f64) -> (f64, f64) {
        let (r1, h1, h2) = (30.0, 10.0, 12.0);
        let (w, d, h) = (14.0, 12.0, 10.0);
        let (r, c) = (2.0, 1.5);
        let vol = PI * r1 * r1 * h1 + PI * r2 * r2 * h2 + w * d * h
            - (1.0 - PI / 4.0) * r * r * h
            - 0.5 * c * c * h;
        let area = 2.0 * PI * r1 * r1
            + 2.0 * PI * r1 * h1
            + 2.0 * PI * r2 * h2
            + 2.0 * (w + d) * h
            + (PI / 2.0 - 2.0) * r * h
            + (2.0_f64.sqrt() - 2.0) * c * h;
        (vol, area)
    }

    #[test]
    fn mixed_part_edit_save_reopen_undo_redo_and_atomic_rollback() {
        let cfg = test_config();
        let mut session = PartSession::new(cfg.clone()).unwrap();
        for cmd in build_mixed_part_commands(20.0) {
            session.apply_command(cmd).unwrap();
        }
        let baseline_bytes = session.save_to_string().unwrap();
        let (exp_v20, exp_a20) = mixed_analytic(20.0);
        let mp20 = session.final_solid().unwrap().mass_properties().unwrap();
        assert!((mp20.volume_mm3 - exp_v20).abs() < 1e-7);
        assert!((mp20.surface_area_mm2 - exp_a20).abs() < 1e-7);

        // Edit R2 = 20.0 -> 24.0
        session.edit_dimension(FeatureId(1), "R2", 24.0).unwrap();
        let edit_rev = session.revision();
        for fid in 1..=6 {
            assert_eq!(session.feature_revisions()[&FeatureId(fid)], edit_rev);
        }
        let (exp_v24, exp_a24) = mixed_analytic(24.0);
        let mp24 = session.final_solid().unwrap().mass_properties().unwrap();
        assert!((mp24.volume_mm3 - exp_v24).abs() < 1e-7);
        assert!((mp24.surface_area_mm2 - exp_a24).abs() < 1e-7);

        // Save and reopen preserves exact document and geometry
        let reopened = session.save_and_reopen().unwrap();
        assert_eq!(
            reopened.save_to_string().unwrap(),
            session.save_to_string().unwrap()
        );
        let mp_re = reopened.final_solid().unwrap().mass_properties().unwrap();
        assert!((mp_re.volume_mm3 - exp_v24).abs() < 1e-7);

        // Clean rebuild matches incremental edit
        let mut clean = session.clone();
        clean.regenerate_all().unwrap();
        let mp_clean = clean.final_solid().unwrap().mass_properties().unwrap();
        assert!((mp_clean.volume_mm3 - mp24.volume_mm3).abs() < 1e-10);

        // Hostile failure: edit R2 = 5.0 (boss footprint radius 9.2195 overflows hub R2=5.0)
        let pre_fail_bytes = session.save_to_string().unwrap();
        let pre_fail_revs = session.feature_revisions().clone();
        let pre_fail_cursor = session.history().cursor();
        let pre_fail_vol = mp24.volume_mm3;

        let err = session.edit_dimension(FeatureId(1), "R2", 5.0).unwrap_err();
        assert!(matches!(
            err,
            ParametricError::InvalidInput { .. } | ParametricError::GeometryError { .. }
        ));
        assert_eq!(session.save_to_string().unwrap(), pre_fail_bytes);
        assert_eq!(session.feature_revisions(), &pre_fail_revs);
        assert_eq!(session.history().cursor(), pre_fail_cursor);
        assert_eq!(
            session
                .final_solid()
                .unwrap()
                .mass_properties()
                .unwrap()
                .volume_mm3,
            pre_fail_vol
        );
        let prop = session.last_failed_proposal().unwrap();
        assert_eq!(prop.first_failing_feature, Some(FeatureId(4)));

        // Out-of-band dimension failure
        assert!(session.edit_dimension(FeatureId(1), "R2", 0.01).is_err());
        assert_eq!(session.save_to_string().unwrap(), pre_fail_bytes);

        // Impossible fillet failure
        assert!(
            session
                .edit_feature_param(FeatureId(5), "radius_mm", 50.0)
                .is_err()
        );
        assert_eq!(session.save_to_string().unwrap(), pre_fail_bytes);

        // Undo R2=24 -> R2=20 returns to exact baseline geometry & bytes (except revision counter)
        session.undo().unwrap();
        let mp_undo = session.final_solid().unwrap().mass_properties().unwrap();
        assert!((mp_undo.volume_mm3 - exp_v20).abs() < 1e-7);
        assert_eq!(
            session.document().features,
            PartSession::load_from_str(&baseline_bytes, cfg.clone())
                .unwrap()
                .document()
                .features
        );

        // Undo all 6 construction commands back to empty start
        for _ in 0..6 {
            session.undo().unwrap();
        }
        assert!(session.document().features.is_empty());
        assert!(session.final_solid().is_none());
        assert!(!session.history().can_undo());

        // Redo all 6 + edit back to R2=24
        for _ in 0..7 {
            session.redo().unwrap();
        }
        let mp_redo = session.final_solid().unwrap().mass_properties().unwrap();
        assert!((mp_redo.volume_mm3 - exp_v24).abs() < 1e-7);
    }
}
