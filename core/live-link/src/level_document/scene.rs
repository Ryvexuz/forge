//! The lines that give an entity a cutscene.

use std::collections::BTreeMap;
use std::fmt::{Display, Write as _};

use super::Components;
use super::text::{Line, Read, number, quoted};
use super::validate::{Checked, at_least_zero, display_name, limit, malformed};

/// Roles of one cutscene that a level can fill.
const MAX_ROLES: usize = 256;

/// A cutscene. It is played by an entity and happens around it: places in the file are relative to
/// this entity.
#[derive(Clone, Debug, PartialEq)]
pub struct Sequence {
    pub asset: String,
    /// It plays from the moment the entity is there. Otherwise a script starts it.
    pub start: bool,
    /// 2 is twice as fast.
    pub speed: f32,
    /// Who plays which role. The file may bring others of its own.
    pub roles: BTreeMap<String, u64>,
}

impl Sequence {
    pub fn new(asset: impl Into<String>) -> Self {
        Self {
            asset: asset.into(),
            start: false,
            speed: 1.0,
            roles: BTreeMap::new(),
        }
    }

    pub(super) fn read(line: &mut Line<'_>) -> Read<Self> {
        let mut out = Self::new(line.name("a sequence asset")?);
        if line.take("speed") {
            out.speed = line.parse("a speed")?;
        }
        out.start = line.take("start");
        Ok(out)
    }

    pub(super) fn write(&self) -> String {
        let mut line = format!("sequence {}", self.asset);
        if self.speed != 1.0 {
            let _ = write!(line, " speed {}", number(self.speed));
        }
        line.push_str(if self.start { " start" } else { "" });
        line
    }

    /// The lines below the first one.
    pub(super) fn role_lines(&self) -> impl Iterator<Item = String> {
        (self.roles.iter()).map(|(role, id)| format!("role {} {id}", quoted(role)))
    }

    pub(super) fn check(&self, at: impl Display, exists: &dyn Fn(u64) -> bool) -> Checked {
        at_least_zero(format_args!("{at} sequence speed"), &[self.speed])?;
        limit("roles", self.roles.len(), MAX_ROLES)?;
        for (role, id) in &self.roles {
            display_name(role)?;
            if !exists(*id) {
                return Err(malformed(format!(
                    "{at} gives the role \"{role}\" to entity {id}, which does not exist"
                )));
            }
        }
        Ok(())
    }
}

/// Adds a `role` line to the sequence given above it.
pub(super) fn role(line: &mut Line<'_>, sequence: &mut Option<Sequence>) -> Read<()> {
    let Some(sequence) = sequence else {
        return Err(line.error("`role` needs a `sequence` line above it"));
    };
    let name = line.text("the name of a role")?;
    let id = line.parse("an entity id")?;
    if sequence.roles.insert(name.clone(), id).is_some() {
        return Err(line.error(format!("the role \"{name}\" is given twice")));
    }
    Ok(())
}

impl Components {
    /// Every entity that a joint, a ride or a cutscene here names. Values of scripts and properties can name
    /// some too.
    pub fn links_mut(&mut self) -> impl Iterator<Item = &mut u64> {
        let joint = self.joint.iter_mut().flat_map(super::Joint::links_mut);
        let joint = joint.chain(self.rides.iter_mut().map(|rides| &mut rides.path));
        joint.chain((self.sequence.iter_mut()).flat_map(|s| s.roles.values_mut()))
    }

    /// See [`links_mut`](Self::links_mut).
    pub fn links(&self) -> impl Iterator<Item = u64> {
        let joint = self.joint.iter().flat_map(super::Joint::links);
        let joint = joint.chain(self.rides.iter().map(|rides| rides.path));
        joint.chain((self.sequence.iter()).flat_map(|s| s.roles.values().copied()))
    }
}
