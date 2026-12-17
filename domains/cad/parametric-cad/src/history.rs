use std::collections::BTreeSet;

use crate::model::{
    FeatureId, FeatureKind, FeatureNode, GeometricConstraint, PartDocument, SketchConstraint,
    validate_identifier,
};
use crate::settings::{ParametricConfig, ParametricError};

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    AddFeature(FeatureNode),
    SetSuppressed {
        feature_id: FeatureId,
        suppressed: bool,
    },
    EditDimension {
        feature_id: FeatureId,
        dim_name: String,
        old_value_mm: f64,
        new_value_mm: f64,
    },
    EditFeatureParam {
        feature_id: FeatureId,
        param_name: String,
        old_value_mm: f64,
        new_value_mm: f64,
    },
    Group {
        label: String,
        commands: Vec<Command>,
    },
    /// Appends one constraint to a `ConstrainedSketch` feature; undo removes it again.
    AddSketchConstraint {
        feature_id: FeatureId,
        constraint: GeometricConstraint,
    },
}

impl Command {
    pub fn validate(&self, config: &ParametricConfig) -> Result<(), ParametricError> {
        self.validate_depth(config, 0)
    }

    fn validate_depth(
        &self,
        config: &ParametricConfig,
        depth: usize,
    ) -> Result<(), ParametricError> {
        match self {
            Self::AddFeature(node) => node.validate(config),
            Self::SetSuppressed { feature_id, .. } => {
                if feature_id.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "command.feature_id",
                        "feature id must be >= 1",
                    ));
                }
                Ok(())
            }
            Self::EditDimension {
                feature_id,
                dim_name,
                old_value_mm,
                new_value_mm,
            } => {
                if feature_id.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "command.feature_id",
                        "feature_id must be >= 1",
                    ));
                }
                validate_identifier(dim_name, "command.dim_name")?;
                let _ = config.validate_dim(*old_value_mm, "command.old_value_mm")?;
                let _ = config.validate_dim(*new_value_mm, "command.new_value_mm")?;
                Ok(())
            }
            Self::EditFeatureParam {
                feature_id,
                param_name,
                old_value_mm,
                new_value_mm,
            } => {
                if feature_id.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "command.feature_id",
                        "feature_id must be >= 1",
                    ));
                }
                match param_name.as_str() {
                    "height_mm" | "depth_mm" => {
                        let _ = config.validate_dim(*old_value_mm, "command.old_value_mm")?;
                        let _ = config.validate_dim(*new_value_mm, "command.new_value_mm")?;
                    }
                    "radius_mm" => {
                        let _ = config.validate_radius(*old_value_mm, "command.old_value_mm")?;
                        let _ = config.validate_radius(*new_value_mm, "command.new_value_mm")?;
                    }
                    "distance_mm" => {
                        let _ = config.validate_chamfer(*old_value_mm, "command.old_value_mm")?;
                        let _ = config.validate_chamfer(*new_value_mm, "command.new_value_mm")?;
                    }
                    "angle_deg" => {
                        let _ = config.validate_angle_deg(*old_value_mm, "command.old_value_mm")?;
                        let _ = config.validate_angle_deg(*new_value_mm, "command.new_value_mm")?;
                    }
                    other => {
                        return Err(ParametricError::invalid_input(
                            "command.param_name",
                            format!("unsupported feature parameter `{other}`"),
                        ));
                    }
                }
                Ok(())
            }
            Self::AddSketchConstraint {
                feature_id,
                constraint,
            } => {
                if feature_id.0 == 0 {
                    return Err(ParametricError::invalid_input(
                        "command.feature_id",
                        "feature_id must be >= 1",
                    ));
                }
                constraint.validate_values(config)
            }
            Self::Group { label, commands } => {
                if depth > 0 {
                    return Err(ParametricError::history(
                        "nested Group commands are forbidden",
                    ));
                }
                validate_identifier(label, "command.group.label")?;
                if commands.is_empty() || commands.len() > config.max_features {
                    return Err(ParametricError::history(format!(
                        "group command count {} outside [1, {}]",
                        commands.len(),
                        config.max_features
                    )));
                }
                for sub in commands {
                    if matches!(sub, Self::Group { .. }) {
                        return Err(ParametricError::history(
                            "nested Group commands are forbidden",
                        ));
                    }
                    sub.validate_depth(config, depth + 1)?;
                }
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandHistory {
    entries: Vec<Command>,
    cursor: usize,
}

impl Default for CommandHistory {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandHistory {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            cursor: 0,
        }
    }

    pub fn from_parts(
        entries: Vec<Command>,
        cursor: usize,
        config: &ParametricConfig,
    ) -> Result<Self, ParametricError> {
        let hist = Self { entries, cursor };
        hist.validate(config)?;
        Ok(hist)
    }

    pub fn entries(&self) -> &[Command] {
        &self.entries
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    pub fn can_redo(&self) -> bool {
        self.cursor < self.entries.len()
    }

    pub fn validate(&self, config: &ParametricConfig) -> Result<(), ParametricError> {
        if self.entries.len() > config.max_history_entries {
            return Err(ParametricError::resource_limit(format!(
                "history entry count {} exceeds max_history_entries={}",
                self.entries.len(),
                config.max_history_entries
            )));
        }
        if self.cursor > self.entries.len() {
            return Err(ParametricError::history(format!(
                "history cursor {} > entries.len() {}",
                self.cursor,
                self.entries.len()
            )));
        }
        for cmd in &self.entries {
            cmd.validate(config)?;
        }
        Ok(())
    }

    pub fn push_committed(
        &mut self,
        cmd: Command,
        config: &ParametricConfig,
    ) -> Result<(), ParametricError> {
        cmd.validate(config)?;
        if config.max_history_entries == 0 {
            return Err(ParametricError::out_of_band(
                "max_history_entries",
                "max_history_entries must be > 0",
            ));
        }

        // Truncate redo tail above cursor
        self.entries.truncate(self.cursor);

        if self.entries.len() == config.max_history_entries {
            self.entries.remove(0);
            self.cursor = self.entries.len();
        }
        self.entries.push(cmd);
        self.cursor = self.entries.len();
        Ok(())
    }

    pub fn step_undo(&mut self) -> Result<&Command, ParametricError> {
        if self.cursor == 0 {
            return Err(ParametricError::history("nothing to undo"));
        }
        self.cursor -= 1;
        Ok(&self.entries[self.cursor])
    }

    pub fn step_redo(&mut self) -> Result<&Command, ParametricError> {
        if self.cursor >= self.entries.len() {
            return Err(ParametricError::history("nothing to redo"));
        }
        let cmd = &self.entries[self.cursor];
        self.cursor += 1;
        Ok(cmd)
    }

    pub fn apply_and_record(
        &mut self,
        doc: &mut PartDocument,
        cmd: Command,
        config: &ParametricConfig,
    ) -> Result<Vec<FeatureId>, ParametricError> {
        cmd.validate(config)?;
        let mut cand_doc = doc.clone();
        let mut cand_hist = self.clone();
        let touched = apply_command_to_document(&mut cand_doc, &cmd, config)?;
        cand_doc.validate(config)?;
        cand_hist.push_committed(cmd, config)?;
        *doc = cand_doc;
        *self = cand_hist;
        Ok(touched)
    }

    pub fn undo_document(
        &mut self,
        doc: &mut PartDocument,
        config: &ParametricConfig,
    ) -> Result<(Vec<FeatureId>, Vec<FeatureId>), ParametricError> {
        if !self.can_undo() {
            return Err(ParametricError::history("nothing to undo"));
        }
        let mut cand_doc = doc.clone();
        let mut cand_hist = self.clone();
        let cmd = cand_hist.step_undo()?.clone();
        let (dirty, removed) = unapply_command_from_document(&mut cand_doc, &cmd, config)?;
        cand_doc.validate(config)?;
        *doc = cand_doc;
        *self = cand_hist;
        Ok((dirty, removed))
    }

    pub fn redo_document(
        &mut self,
        doc: &mut PartDocument,
        config: &ParametricConfig,
    ) -> Result<Vec<FeatureId>, ParametricError> {
        if !self.can_redo() {
            return Err(ParametricError::history("nothing to redo"));
        }
        let mut cand_doc = doc.clone();
        let mut cand_hist = self.clone();
        let cmd = cand_hist.step_redo()?.clone();
        let touched = apply_command_to_document(&mut cand_doc, &cmd, config)?;
        cand_doc.validate(config)?;
        *doc = cand_doc;
        *self = cand_hist;
        Ok(touched)
    }
}

pub fn apply_command_to_document(
    doc: &mut PartDocument,
    cmd: &Command,
    config: &ParametricConfig,
) -> Result<Vec<FeatureId>, ParametricError> {
    cmd.validate(config)?;
    let mut touched = BTreeSet::new();
    apply_inner(doc, cmd, config, &mut touched)?;
    Ok(touched.into_iter().collect())
}

fn set_suppression(
    doc: &mut PartDocument,
    id: FeatureId,
    suppressed: bool,
) -> Result<(), ParametricError> {
    if doc.feature(id).is_none() {
        return Err(ParametricError::invalid_input(
            "suppression",
            format!("unknown feature {}", id.0),
        ));
    }
    let changed = if suppressed {
        doc.suppressed.insert(id)
    } else {
        doc.suppressed.remove(&id)
    };
    if !changed {
        return Err(ParametricError::history(format!(
            "stale suppression state for feature {}",
            id.0
        )));
    }
    Ok(())
}

fn apply_inner(
    doc: &mut PartDocument,
    cmd: &Command,
    config: &ParametricConfig,
    touched: &mut BTreeSet<FeatureId>,
) -> Result<(), ParametricError> {
    match cmd {
        Command::SetSuppressed {
            feature_id,
            suppressed,
        } => {
            set_suppression(doc, *feature_id, *suppressed)?;
            touched.insert(*feature_id);
        }
        Command::AddFeature(node) => {
            if doc.feature(node.id).is_some() {
                return Err(ParametricError::duplicate_id(
                    "feature",
                    node.id.0.to_string(),
                ));
            }
            if doc.features.len() >= config.max_features {
                return Err(ParametricError::resource_limit(format!(
                    "feature count exceeds max_features={}",
                    config.max_features
                )));
            }
            doc.features.push(node.clone());
            touched.insert(node.id);
        }
        Command::EditDimension {
            feature_id,
            dim_name,
            old_value_mm,
            new_value_mm,
        } => {
            set_dimension_value(doc, *feature_id, dim_name, *old_value_mm, *new_value_mm)?;
            touched.insert(*feature_id);
        }
        Command::EditFeatureParam {
            feature_id,
            param_name,
            old_value_mm,
            new_value_mm,
        } => {
            set_feature_param_value(doc, *feature_id, param_name, *old_value_mm, *new_value_mm)?;
            touched.insert(*feature_id);
        }
        Command::AddSketchConstraint {
            feature_id,
            constraint,
        } => {
            constrained_sketch_constraints_mut(doc, *feature_id)?.push(constraint.clone());
            touched.insert(*feature_id);
        }
        Command::Group { commands, .. } => {
            for sub in commands {
                apply_inner(doc, sub, config, touched)?;
            }
        }
    }
    Ok(())
}

pub fn unapply_command_from_document(
    doc: &mut PartDocument,
    cmd: &Command,
    config: &ParametricConfig,
) -> Result<(Vec<FeatureId>, Vec<FeatureId>), ParametricError> {
    cmd.validate(config)?;
    let mut dirty = BTreeSet::new();
    let mut removed = BTreeSet::new();
    unapply_inner(doc, cmd, &mut dirty, &mut removed)?;
    // Any removed feature is no longer in doc so remove it from dirty list
    for r in &removed {
        dirty.remove(r);
    }
    Ok((dirty.into_iter().collect(), removed.into_iter().collect()))
}

fn unapply_inner(
    doc: &mut PartDocument,
    cmd: &Command,
    dirty: &mut BTreeSet<FeatureId>,
    removed: &mut BTreeSet<FeatureId>,
) -> Result<(), ParametricError> {
    match cmd {
        Command::SetSuppressed {
            feature_id,
            suppressed,
        } => {
            set_suppression(doc, *feature_id, !*suppressed)?;
            dirty.insert(*feature_id);
        }
        Command::AddFeature(node) => {
            let pos = doc
                .features
                .iter()
                .position(|f| f.id == node.id)
                .ok_or_else(|| {
                    ParametricError::history(format!(
                        "cannot undo AddFeature({}): feature not present",
                        node.id.0
                    ))
                })?;
            // Check no remaining feature depends on node.id
            for other in &doc.features {
                if other.id != node.id && other.dependencies().contains(&node.id) {
                    return Err(ParametricError::history(format!(
                        "cannot undo AddFeature({}): feature {} still depends on it",
                        node.id.0, other.id.0
                    )));
                }
            }
            doc.features.remove(pos);
            removed.insert(node.id);
        }
        Command::EditDimension {
            feature_id,
            dim_name,
            old_value_mm,
            new_value_mm,
        } => {
            set_dimension_value(doc, *feature_id, dim_name, *new_value_mm, *old_value_mm)?;
            dirty.insert(*feature_id);
        }
        Command::EditFeatureParam {
            feature_id,
            param_name,
            old_value_mm,
            new_value_mm,
        } => {
            set_feature_param_value(doc, *feature_id, param_name, *new_value_mm, *old_value_mm)?;
            dirty.insert(*feature_id);
        }
        Command::AddSketchConstraint {
            feature_id,
            constraint,
        } => {
            let constraints = constrained_sketch_constraints_mut(doc, *feature_id)?;
            if constraints.last() != Some(constraint) {
                return Err(ParametricError::history(format!(
                    "cannot undo AddSketchConstraint on feature {}: last constraint differs",
                    feature_id.0
                )));
            }
            constraints.pop();
            dirty.insert(*feature_id);
        }
        Command::Group { commands, .. } => {
            for sub in commands.iter().rev() {
                unapply_inner(doc, sub, dirty, removed)?;
            }
        }
    }
    Ok(())
}

pub fn get_dimension_value(
    doc: &PartDocument,
    feature_id: FeatureId,
    dim_name: &str,
) -> Result<f64, ParametricError> {
    let node = doc.feature(feature_id).ok_or_else(|| {
        ParametricError::missing_reference(feature_id.0, format!("feature {}", feature_id.0))
    })?;
    match &node.kind {
        FeatureKind::Sketch(s) => {
            for c in &s.constraints {
                if let SketchConstraint::NamedDimension { name, value_mm, .. } = c
                    && name == dim_name
                {
                    return Ok(*value_mm);
                }
            }
            Err(ParametricError::missing_reference(
                feature_id.0,
                format!("dim:{dim_name}"),
            ))
        }
        FeatureKind::ConstrainedSketch(cs) => cs.dimension(dim_name).ok_or_else(|| {
            ParametricError::missing_reference(feature_id.0, format!("dim:{dim_name}"))
        }),
        FeatureKind::Extrude(e) => {
            if e.height_dim_name.as_deref() == Some(dim_name) {
                Ok(e.height_mm)
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        FeatureKind::CircleSketch(cs) => {
            if cs.radius_dim_name.as_deref() == Some(dim_name) {
                Ok(cs.radius_mm)
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        FeatureKind::ExtrudeCut(ec) => {
            if ec.depth_dim_name.as_deref() == Some(dim_name) {
                Ok(ec.depth_mm)
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        FeatureKind::Hole(h) => {
            if h.radius_dim_name.as_deref() == Some(dim_name) {
                Ok(h.radius_mm)
            } else if h.depth_dim_name.as_deref() == Some(dim_name) {
                Ok(h.depth_mm)
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        FeatureKind::FilletSet(fs) => {
            if fs.radius_dim_name.as_deref() == Some(dim_name) {
                Ok(fs.radius_mm)
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        _ => Err(ParametricError::missing_reference(
            feature_id.0,
            format!("dim:{dim_name}"),
        )),
    }
}

pub fn get_feature_param_value(
    doc: &PartDocument,
    feature_id: FeatureId,
    param_name: &str,
) -> Result<f64, ParametricError> {
    let node = doc.feature(feature_id).ok_or_else(|| {
        ParametricError::missing_reference(feature_id.0, format!("feature {}", feature_id.0))
    })?;
    match (&node.kind, param_name) {
        (FeatureKind::Extrude(e), "height_mm") => Ok(e.height_mm),
        (FeatureKind::Fillet(f), "radius_mm") => Ok(f.radius_mm),
        (FeatureKind::Chamfer(c), "distance_mm") => Ok(c.distance_mm),
        (FeatureKind::Revolve(r), "angle_deg") => Ok(r.angle_deg),
        (FeatureKind::CircleSketch(cs), "radius_mm") => Ok(cs.radius_mm),
        (FeatureKind::ExtrudeCut(ec), "depth_mm") => Ok(ec.depth_mm),
        (FeatureKind::Hole(h), "radius_mm") => Ok(h.radius_mm),
        (FeatureKind::Hole(h), "depth_mm") => Ok(h.depth_mm),
        (FeatureKind::FilletSet(fs), "radius_mm") => Ok(fs.radius_mm),
        _ => Err(ParametricError::invalid_input(
            "feature_param",
            format!(
                "feature {} does not support parameter `{param_name}`",
                feature_id.0
            ),
        )),
    }
}

fn set_dimension_value(
    doc: &mut PartDocument,
    feature_id: FeatureId,
    dim_name: &str,
    expected_old: f64,
    target_new: f64,
) -> Result<(), ParametricError> {
    let node = doc.feature_mut(feature_id).ok_or_else(|| {
        ParametricError::missing_reference(feature_id.0, format!("feature {}", feature_id.0))
    })?;
    match &mut node.kind {
        FeatureKind::Sketch(s) => {
            for c in &mut s.constraints {
                if let SketchConstraint::NamedDimension { name, value_mm, .. } = c
                    && name == dim_name
                {
                    if (*value_mm - expected_old).abs() > 1e-12 {
                        return Err(ParametricError::history(format!(
                            "dimension `{dim_name}` expected old value {expected_old}, found {value_mm}"
                        )));
                    }
                    *value_mm = target_new;
                    return Ok(());
                }
            }
            Err(ParametricError::missing_reference(
                feature_id.0,
                format!("dim:{dim_name}"),
            ))
        }
        FeatureKind::ConstrainedSketch(cs) => {
            let slot = cs.dimension_mut(dim_name).ok_or_else(|| {
                ParametricError::missing_reference(feature_id.0, format!("dim:{dim_name}"))
            })?;
            if (*slot - expected_old).abs() > 1e-12 {
                return Err(ParametricError::history(format!(
                    "dimension `{dim_name}` expected old value {expected_old}, found {}",
                    *slot
                )));
            }
            *slot = target_new;
            Ok(())
        }
        FeatureKind::Extrude(e) => {
            if e.height_dim_name.as_deref() == Some(dim_name) {
                if (e.height_mm - expected_old).abs() > 1e-12 {
                    return Err(ParametricError::history(format!(
                        "dimension `{dim_name}` expected old value {expected_old}, found {}",
                        e.height_mm
                    )));
                }
                e.height_mm = target_new;
                Ok(())
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        FeatureKind::CircleSketch(cs) => {
            if cs.radius_dim_name.as_deref() == Some(dim_name) {
                if (cs.radius_mm - expected_old).abs() > 1e-12 {
                    return Err(ParametricError::history(format!(
                        "dimension `{dim_name}` expected old value {expected_old}, found {}",
                        cs.radius_mm
                    )));
                }
                cs.radius_mm = target_new;
                Ok(())
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        FeatureKind::ExtrudeCut(ec) => {
            if ec.depth_dim_name.as_deref() == Some(dim_name) {
                if (ec.depth_mm - expected_old).abs() > 1e-12 {
                    return Err(ParametricError::history(format!(
                        "dimension `{dim_name}` expected old value {expected_old}, found {}",
                        ec.depth_mm
                    )));
                }
                ec.depth_mm = target_new;
                Ok(())
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        FeatureKind::Hole(h) => {
            let slot = if h.radius_dim_name.as_deref() == Some(dim_name) {
                &mut h.radius_mm
            } else if h.depth_dim_name.as_deref() == Some(dim_name) {
                &mut h.depth_mm
            } else {
                return Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ));
            };
            if (*slot - expected_old).abs() > 1e-12 {
                return Err(ParametricError::history(format!(
                    "dimension `{dim_name}` expected old value {expected_old}, found {}",
                    *slot
                )));
            }
            *slot = target_new;
            Ok(())
        }
        FeatureKind::FilletSet(fs) => {
            if fs.radius_dim_name.as_deref() == Some(dim_name) {
                if (fs.radius_mm - expected_old).abs() > 1e-12 {
                    return Err(ParametricError::history(format!(
                        "dimension `{dim_name}` expected old value {expected_old}, found {}",
                        fs.radius_mm
                    )));
                }
                fs.radius_mm = target_new;
                Ok(())
            } else {
                Err(ParametricError::missing_reference(
                    feature_id.0,
                    format!("dim:{dim_name}"),
                ))
            }
        }
        _ => Err(ParametricError::missing_reference(
            feature_id.0,
            format!("dim:{dim_name}"),
        )),
    }
}

fn constrained_sketch_constraints_mut(
    doc: &mut PartDocument,
    feature_id: FeatureId,
) -> Result<&mut Vec<GeometricConstraint>, ParametricError> {
    let node = doc.feature_mut(feature_id).ok_or_else(|| {
        ParametricError::missing_reference(feature_id.0, format!("feature {}", feature_id.0))
    })?;
    match &mut node.kind {
        FeatureKind::ConstrainedSketch(cs) => Ok(&mut cs.constraints),
        _ => Err(ParametricError::invalid_input(
            "command.feature_id",
            format!("feature {} is not a ConstrainedSketch", feature_id.0),
        )),
    }
}

fn set_feature_param_value(
    doc: &mut PartDocument,
    feature_id: FeatureId,
    param_name: &str,
    expected_old: f64,
    target_new: f64,
) -> Result<(), ParametricError> {
    let node = doc.feature_mut(feature_id).ok_or_else(|| {
        ParametricError::missing_reference(feature_id.0, format!("feature {}", feature_id.0))
    })?;
    let slot = match (&mut node.kind, param_name) {
        (FeatureKind::Extrude(e), "height_mm") => &mut e.height_mm,
        (FeatureKind::Fillet(f), "radius_mm") => &mut f.radius_mm,
        (FeatureKind::Chamfer(c), "distance_mm") => &mut c.distance_mm,
        (FeatureKind::Revolve(r), "angle_deg") => &mut r.angle_deg,
        (FeatureKind::CircleSketch(cs), "radius_mm") => &mut cs.radius_mm,
        (FeatureKind::ExtrudeCut(ec), "depth_mm") => &mut ec.depth_mm,
        (FeatureKind::Hole(h), "radius_mm") => &mut h.radius_mm,
        (FeatureKind::Hole(h), "depth_mm") => &mut h.depth_mm,
        (FeatureKind::FilletSet(fs), "radius_mm") => &mut fs.radius_mm,
        _ => {
            return Err(ParametricError::invalid_input(
                "feature_param",
                format!(
                    "feature {} does not support parameter `{param_name}`",
                    feature_id.0
                ),
            ));
        }
    };
    if (*slot - expected_old).abs() > 1e-12 {
        return Err(ParametricError::history(format!(
            "parameter `{param_name}` expected old value {expected_old}, found {}",
            *slot
        )));
    }
    *slot = target_new;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        DimensionAxis, ExtrudeSpec, SketchPlane, SketchPoint, SketchSegment, SketchSpec,
    };
    use std::path::PathBuf;

    fn test_config() -> ParametricConfig {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        ParametricConfig::load_from_crate_dir(&crate_dir).unwrap()
    }

    fn rect_sketch(id: u64, w: f64, d: f64) -> FeatureNode {
        FeatureNode {
            id: FeatureId(id),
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
                        name: "w".into(),
                        p1: 0,
                        p2: 1,
                        axis: DimensionAxis::X,
                        value_mm: w,
                    },
                    SketchConstraint::Vertical { p1: 1, p2: 2 },
                    SketchConstraint::NamedDimension {
                        name: "d".into(),
                        p1: 1,
                        p2: 2,
                        axis: DimensionAxis::Y,
                        value_mm: d,
                    },
                    SketchConstraint::Horizontal { p1: 3, p2: 2 },
                    SketchConstraint::Vertical { p1: 0, p2: 3 },
                ],
            }),
        }
    }

    #[test]
    fn undo_redo_invalidation_group_rollback_and_cap_eviction() {
        let mut cfg = test_config();
        cfg.max_history_entries = 3;

        let mut doc = PartDocument::new();
        let mut hist = CommandHistory::new();

        hist.apply_and_record(
            &mut doc,
            Command::AddFeature(rect_sketch(1, 10.0, 20.0)),
            &cfg,
        )
        .unwrap();
        hist.apply_and_record(
            &mut doc,
            Command::EditDimension {
                feature_id: FeatureId(1),
                dim_name: "w".into(),
                old_value_mm: 10.0,
                new_value_mm: 15.0,
            },
            &cfg,
        )
        .unwrap();
        hist.apply_and_record(
            &mut doc,
            Command::EditDimension {
                feature_id: FeatureId(1),
                dim_name: "w".into(),
                old_value_mm: 15.0,
                new_value_mm: 25.0,
            },
            &cfg,
        )
        .unwrap();

        assert_eq!(hist.entries().len(), 3);
        assert_eq!(hist.cursor(), 3);
        assert_eq!(get_dimension_value(&doc, FeatureId(1), "w").unwrap(), 25.0);

        // Undo once -> w = 15.0, cursor = 2
        hist.undo_document(&mut doc, &cfg).unwrap();
        assert_eq!(hist.cursor(), 2);
        assert_eq!(get_dimension_value(&doc, FeatureId(1), "w").unwrap(), 15.0);

        // New edit after undo invalidates redo entry (w -> 25.0)
        hist.apply_and_record(
            &mut doc,
            Command::EditDimension {
                feature_id: FeatureId(1),
                dim_name: "d".into(),
                old_value_mm: 20.0,
                new_value_mm: 30.0,
            },
            &cfg,
        )
        .unwrap();
        assert_eq!(hist.entries().len(), 3);
        assert_eq!(hist.cursor(), 3);
        assert!(!hist.can_redo());

        // Pushing 4th entry evicts oldest entry (entries[0]) while keeping capacity = 3
        hist.apply_and_record(
            &mut doc,
            Command::AddFeature(FeatureNode {
                id: FeatureId(2),
                kind: FeatureKind::Extrude(ExtrudeSpec {
                    sketch: FeatureId(1),
                    base_solid: None,
                    attach_face: None,
                    height_mm: 5.0,
                    height_dim_name: None,
                    direction_sign: 1,
                }),
            }),
            &cfg,
        )
        .unwrap();
        assert_eq!(hist.entries().len(), 3);
        assert_eq!(hist.cursor(), 3);

        // Failing group must roll back atomically
        let snapshot_doc = doc.clone();
        let snapshot_hist = hist.clone();
        let bad_group = Command::Group {
            label: "bad_grp".into(),
            commands: vec![
                Command::EditDimension {
                    feature_id: FeatureId(1),
                    dim_name: "w".into(),
                    old_value_mm: 15.0,
                    new_value_mm: 40.0,
                },
                Command::EditDimension {
                    feature_id: FeatureId(1),
                    dim_name: "nonexistent".into(),
                    old_value_mm: 1.0,
                    new_value_mm: 2.0,
                },
            ],
        };
        assert!(hist.apply_and_record(&mut doc, bad_group, &cfg).is_err());
        assert_eq!(doc, snapshot_doc);
        assert_eq!(hist, snapshot_hist);
    }
}
