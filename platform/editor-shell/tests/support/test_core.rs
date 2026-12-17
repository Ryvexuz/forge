//! Counting test implementation of [`CoreAccess`] for integration tests (`d15`, `d23`, `d25`).

use editor_shell::protocol::{CoreEdit, CoreValue};
use editor_shell::services::{
    CoreAccess, CoreEditError, PropertyDescriptor, PropertyType, WireframeEdge,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone)]
pub struct TestObject {
    pub id: u64,
    pub name: String,
    pub props: BTreeMap<String, (PropertyType, CoreValue, bool)>,
}

pub struct TestCore {
    revision: u64,
    selected: Option<u64>,
    objects: BTreeMap<u64, TestObject>,
    edges: Vec<WireframeEdge>,
    logs: Vec<String>,
    copy_calls: AtomicU64,
}

impl Default for TestCore {
    fn default() -> Self {
        Self::new()
    }
}

impl TestCore {
    pub fn new() -> Self {
        let mut objects = BTreeMap::new();
        for id in 1..=10_000u64 {
            let mut props = BTreeMap::new();
            if id <= 5 {
                for p in 0..200 {
                    let key = format!("prop_{p}");
                    let val = match p % 4 {
                        0 => (
                            PropertyType::Float,
                            CoreValue::Float((p as f64) * 0.5),
                            true,
                        ),
                        1 => (PropertyType::Int, CoreValue::Int(p as i64), true),
                        2 => (PropertyType::Bool, CoreValue::Bool(p % 2 == 0), true),
                        _ => (
                            PropertyType::Text,
                            CoreValue::Text(format!("val_{id}_{p}")),
                            true,
                        ),
                    };
                    props.insert(key, val);
                }
                props.insert(
                    "readonly_tag".to_string(),
                    (PropertyType::Int, CoreValue::Int(42), false),
                );
            }
            objects.insert(
                id,
                TestObject {
                    id,
                    name: format!("object_{id:05}"),
                    props,
                },
            );
        }

        let mut edges = Vec::with_capacity(1000);
        for i in 0..1000 {
            let a = (i * 7) % 300;
            let b = (i * 13 + 17) % 200;
            edges.push(WireframeEdge {
                x0: a,
                y0: b,
                x1: (a + 41) % 300,
                y1: (b + 29) % 200,
            });
        }

        let logs = (0..10_000)
            .map(|i| format!("log line {i:05}: ok"))
            .collect();

        Self {
            revision: 1,
            selected: Some(1),
            objects,
            edges,
            logs,
            copy_calls: AtomicU64::new(0),
        }
    }

    #[allow(dead_code)]
    pub fn get_prop(&self, object_id: u64, key: &str) -> Option<&CoreValue> {
        self.objects
            .get(&object_id)
            .and_then(|o| o.props.get(key))
            .map(|(_, v, _)| v)
    }

    fn validate_edit(&self, index: usize, edit: &CoreEdit) -> Result<(), CoreEditError> {
        match edit {
            CoreEdit::SelectObject { object_id } => {
                if !self.objects.contains_key(object_id) {
                    return Err(CoreEditError::UnknownObject {
                        index,
                        id: *object_id,
                    });
                }
                Ok(())
            }
            CoreEdit::SetProperty {
                object_id,
                key,
                value,
            } => {
                let obj = self
                    .objects
                    .get(object_id)
                    .ok_or(CoreEditError::UnknownObject {
                        index,
                        id: *object_id,
                    })?;
                let (expected_ty, _, editable) =
                    obj.props
                        .get(key)
                        .ok_or_else(|| CoreEditError::UnknownProperty {
                            index,
                            id: *object_id,
                            key: key.clone(),
                        })?;
                if !*editable {
                    return Err(CoreEditError::ReadOnly {
                        index,
                        key: key.clone(),
                    });
                }
                match (expected_ty, value) {
                    (PropertyType::Bool, CoreValue::Bool(_)) => Ok(()),
                    (PropertyType::Int, CoreValue::Int(i)) => {
                        if *i < -1_000_000 || *i > 1_000_000 {
                            return Err(CoreEditError::OutOfRange {
                                index,
                                key: key.clone(),
                            });
                        }
                        Ok(())
                    }
                    (PropertyType::Float, CoreValue::Float(v)) => {
                        if !v.is_finite() {
                            return Err(CoreEditError::NonFiniteFloat {
                                index,
                                key: key.clone(),
                            });
                        }
                        if *v < -1_000_000.0 || *v > 1_000_000.0 {
                            return Err(CoreEditError::OutOfRange {
                                index,
                                key: key.clone(),
                            });
                        }
                        Ok(())
                    }
                    (PropertyType::Text, CoreValue::Text(_)) => Ok(()),
                    (PropertyType::Id, CoreValue::Id(target)) => {
                        if !self.objects.contains_key(target) {
                            return Err(CoreEditError::UnknownObject { index, id: *target });
                        }
                        Ok(())
                    }
                    _ => Err(CoreEditError::TypeMismatch {
                        index,
                        key: key.clone(),
                        expected: format!("{expected_ty:?}"),
                        got: format!("{value:?}"),
                    }),
                }
            }
        }
    }
}

impl CoreAccess for TestCore {
    fn revision(&self) -> u64 {
        self.revision
    }

    fn content_hash(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |hash: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *hash ^= b as u64;
                *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        mix(&mut h, &self.revision.to_le_bytes());
        mix(&mut h, &self.selected.unwrap_or(0).to_le_bytes());
        for obj in self.objects.values() {
            if obj.props.is_empty() && obj.id > 5 {
                continue;
            }
            mix(&mut h, &obj.id.to_le_bytes());
            for (k, (_, v, _)) in &obj.props {
                mix(&mut h, k.as_bytes());
                match v {
                    CoreValue::Bool(b) => mix(&mut h, &[u8::from(*b)]),
                    CoreValue::Int(i) => mix(&mut h, &i.to_le_bytes()),
                    CoreValue::Float(f) => mix(&mut h, &f.to_bits().to_le_bytes()),
                    CoreValue::Text(s) => mix(&mut h, s.as_bytes()),
                    CoreValue::Id(id) => mix(&mut h, &id.to_le_bytes()),
                }
            }
        }
        h
    }

    fn selected_id(&self) -> Option<u64> {
        self.selected
    }

    fn object_exists(&self, id: u64) -> bool {
        self.objects.contains_key(&id)
    }

    fn wireframe_edges(&self, _id: u64, out: &mut Vec<WireframeEdge>) {
        out.extend_from_slice(&self.edges);
    }

    fn properties_for(&self, id: u64) -> Vec<PropertyDescriptor> {
        let Some(obj) = self.objects.get(&id) else {
            return Vec::new();
        };
        obj.props
            .iter()
            .map(|(k, (ty, val, ed))| PropertyDescriptor {
                object_id: id,
                key: k.clone(),
                ty: ty.clone(),
                value: val.clone(),
                editable: *ed,
            })
            .collect()
    }

    fn outliner_count(&self) -> usize {
        self.objects.len()
    }

    fn outliner_range(&self, start: usize, count: usize, out: &mut Vec<(u64, String)>) {
        for obj in self.objects.values().skip(start).take(count) {
            out.push((obj.id, obj.name.clone()));
        }
    }

    fn log_count(&self) -> usize {
        self.logs.len()
    }

    fn log_range(&self, start: usize, count: usize, out: &mut Vec<String>) {
        for line in self.logs.iter().skip(start).take(count) {
            out.push(line.clone());
        }
    }

    fn apply_checked(&mut self, edits: &[CoreEdit]) -> Result<u64, CoreEditError> {
        if edits.is_empty() {
            return Err(CoreEditError::EmptyBatch);
        }
        // Phase 1: validate the entire batch before mutating any state (atomic).
        for (idx, edit) in edits.iter().enumerate() {
            self.validate_edit(idx, edit)?;
        }
        // Phase 2: apply all edits atomically.
        for edit in edits {
            match edit {
                CoreEdit::SelectObject { object_id } => {
                    self.selected = Some(*object_id);
                }
                CoreEdit::SetProperty {
                    object_id,
                    key,
                    value,
                } => {
                    if let Some(obj) = self.objects.get_mut(object_id)
                        && let Some((_, slot_val, _)) = obj.props.get_mut(key)
                    {
                        *slot_val = value.clone();
                    }
                }
            }
        }
        self.revision = self.revision.saturating_add(1);
        Ok(self.revision)
    }

    fn validate(&self) -> Result<(), String> {
        if let Some(sel) = self.selected
            && !self.objects.contains_key(&sel)
        {
            return Err(format!("dangling selected id {sel}"));
        }
        if self.revision == 0 {
            return Err("revision must be >= 1".to_string());
        }
        for obj in self.objects.values() {
            for (k, (ty, val, _)) in &obj.props {
                match (ty, val) {
                    (PropertyType::Float, CoreValue::Float(f)) if !f.is_finite() => {
                        return Err(format!("non-finite float in {}.{k}", obj.id));
                    }
                    (PropertyType::Id, CoreValue::Id(target))
                        if !self.objects.contains_key(target) =>
                    {
                        return Err(format!("dangling id ref in {}.{k}", obj.id));
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn copy_call_count(&self) -> u64 {
        self.copy_calls.load(Ordering::Relaxed)
    }

    fn snapshot_copy_forbidden(&self) -> Vec<u8> {
        self.copy_calls.fetch_add(1, Ordering::Relaxed);
        Vec::new()
    }
}
