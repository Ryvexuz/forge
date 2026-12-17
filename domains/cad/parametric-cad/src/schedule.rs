use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::model::{FeatureId, FeatureNode, PartDocument};
use crate::settings::{ParametricConfig, ParametricError};

pub fn validate_dag(doc: &PartDocument, config: &ParametricConfig) -> Result<(), ParametricError> {
    if doc.features.len() > config.max_features {
        return Err(ParametricError::resource_limit(format!(
            "feature count {} exceeds max_features={}",
            doc.features.len(),
            config.max_features
        )));
    }

    let mut id_map: BTreeMap<FeatureId, &FeatureNode> = BTreeMap::new();
    for node in &doc.features {
        if node.id.0 == 0 {
            return Err(ParametricError::invalid_input(
                "feature.id",
                "feature id must be >= 1",
            ));
        }
        if id_map.insert(node.id, node).is_some() {
            return Err(ParametricError::duplicate_id(
                "feature",
                node.id.0.to_string(),
            ));
        }
    }

    let mut in_degree: BTreeMap<FeatureId, usize> = BTreeMap::new();
    let mut children: BTreeMap<FeatureId, BTreeSet<FeatureId>> = BTreeMap::new();
    for &id in id_map.keys() {
        in_degree.insert(id, 0);
        children.insert(id, BTreeSet::new());
    }

    for (&id, node) in &id_map {
        let mut unique_deps = BTreeSet::new();
        for dep in node.dependencies() {
            if dep == id {
                return Err(ParametricError::CycleDetected { feature_id: id.0 });
            }
            if !id_map.contains_key(&dep) {
                return Err(ParametricError::DanglingDependency {
                    feature_id: id.0,
                    missing_parent: dep.0,
                });
            }
            unique_deps.insert(dep);
        }
        *in_degree.get_mut(&id).unwrap() = unique_deps.len();
        for dep in unique_deps {
            children.get_mut(&dep).unwrap().insert(id);
        }
    }

    let mut ready: BTreeSet<FeatureId> = in_degree
        .iter()
        .filter_map(|(&id, &deg)| if deg == 0 { Some(id) } else { None })
        .collect();

    let mut visited = 0usize;
    while let Some(id) = ready.pop_first() {
        visited += 1;
        for &child in &children[&id] {
            let deg = in_degree.get_mut(&child).unwrap();
            *deg -= 1;
            if *deg == 0 {
                ready.insert(child);
            }
        }
    }

    if visited != id_map.len() {
        let cycle_id = in_degree
            .iter()
            .find_map(|(&id, &deg)| if deg > 0 { Some(id.0) } else { None })
            .unwrap_or(0);
        return Err(ParametricError::CycleDetected {
            feature_id: cycle_id,
        });
    }

    Ok(())
}

pub fn dirty_descendants(
    doc: &PartDocument,
    root_dirty: &[FeatureId],
) -> Result<BTreeSet<FeatureId>, ParametricError> {
    let mut id_set = BTreeSet::new();
    let mut children: BTreeMap<FeatureId, BTreeSet<FeatureId>> = BTreeMap::new();
    for node in &doc.features {
        if !id_set.insert(node.id) {
            return Err(ParametricError::duplicate_id(
                "feature",
                node.id.0.to_string(),
            ));
        }
        children.insert(node.id, BTreeSet::new());
    }

    for node in &doc.features {
        for dep in node.dependencies() {
            if dep == node.id {
                return Err(ParametricError::CycleDetected {
                    feature_id: node.id.0,
                });
            }
            let Some(ch) = children.get_mut(&dep) else {
                return Err(ParametricError::DanglingDependency {
                    feature_id: node.id.0,
                    missing_parent: dep.0,
                });
            };
            ch.insert(node.id);
        }
    }

    let mut dirty = BTreeSet::new();
    let mut queue = VecDeque::new();
    for &root in root_dirty {
        if !id_set.contains(&root) {
            return Err(ParametricError::invalid_input(
                "dirty_descendants",
                format!("unknown root feature {}", root.0),
            ));
        }
        if dirty.insert(root) {
            queue.push_back(root);
        }
    }

    while let Some(cur) = queue.pop_front() {
        if let Some(ch) = children.get(&cur) {
            for &next in ch {
                if dirty.insert(next) {
                    queue.push_back(next);
                }
            }
        }
    }

    Ok(dirty)
}

pub fn evaluation_order(
    doc: &PartDocument,
    dirty: &BTreeSet<FeatureId>,
) -> Result<Vec<FeatureId>, ParametricError> {
    if dirty.is_empty() {
        return Ok(Vec::new());
    }

    let mut id_map: BTreeMap<FeatureId, &FeatureNode> = BTreeMap::new();
    for node in &doc.features {
        if id_map.insert(node.id, node).is_some() {
            return Err(ParametricError::duplicate_id(
                "feature",
                node.id.0.to_string(),
            ));
        }
    }

    for &id in dirty {
        if !id_map.contains_key(&id) {
            return Err(ParametricError::invalid_input(
                "evaluation_order",
                format!("dirty feature {} does not exist in document", id.0),
            ));
        }
    }

    let mut in_degree: BTreeMap<FeatureId, usize> = BTreeMap::new();
    let mut dirty_children: BTreeMap<FeatureId, BTreeSet<FeatureId>> = BTreeMap::new();
    for &id in dirty {
        in_degree.insert(id, 0);
        dirty_children.insert(id, BTreeSet::new());
    }

    for &id in dirty {
        let node = id_map[&id];
        let mut unique_dirty_deps = BTreeSet::new();
        for dep in node.dependencies() {
            if dep == id {
                return Err(ParametricError::CycleDetected { feature_id: id.0 });
            }
            if !id_map.contains_key(&dep) {
                return Err(ParametricError::DanglingDependency {
                    feature_id: id.0,
                    missing_parent: dep.0,
                });
            }
            if dirty.contains(&dep) {
                unique_dirty_deps.insert(dep);
            }
        }
        *in_degree.get_mut(&id).unwrap() = unique_dirty_deps.len();
        for dep in unique_dirty_deps {
            dirty_children.get_mut(&dep).unwrap().insert(id);
        }
    }

    let mut ready: BTreeSet<FeatureId> = in_degree
        .iter()
        .filter_map(|(&id, &deg)| if deg == 0 { Some(id) } else { None })
        .collect();

    let mut order = Vec::with_capacity(dirty.len());
    while let Some(id) = ready.pop_first() {
        order.push(id);
        for &child in &dirty_children[&id] {
            let deg = in_degree.get_mut(&child).unwrap();
            *deg -= 1;
            if *deg == 0 {
                ready.insert(child);
            }
        }
    }

    if order.len() != dirty.len() {
        let cycle_id = in_degree
            .iter()
            .find_map(|(&id, &deg)| if deg > 0 { Some(id.0) } else { None })
            .unwrap_or(0);
        return Err(ParametricError::CycleDetected {
            feature_id: cycle_id,
        });
    }

    Ok(order)
}

pub fn full_evaluation_order(doc: &PartDocument) -> Result<Vec<FeatureId>, ParametricError> {
    let all: BTreeSet<FeatureId> = doc.features.iter().map(|f| f.id).collect();
    evaluation_order(doc, &all)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ExtrudeSpec, FeatureKind, FilletSpec, SemanticRef, SketchConstraint, SketchPlane,
        SketchPoint, SketchSegment, SketchSpec,
    };
    use brep_kernel::brep::TopoRole;
    use std::path::PathBuf;

    fn test_config() -> ParametricConfig {
        let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        ParametricConfig::load_from_crate_dir(&crate_dir).unwrap()
    }

    fn dummy_sketch(id: u64) -> FeatureNode {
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
                        x: 10.0,
                        y: 0.0,
                    },
                    SketchPoint {
                        id: 2,
                        x: 10.0,
                        y: 10.0,
                    },
                    SketchPoint {
                        id: 3,
                        x: 0.0,
                        y: 10.0,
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
                constraints: vec![SketchConstraint::FixedPoint {
                    point: 0,
                    x: 0.0,
                    y: 0.0,
                }],
            }),
        }
    }

    #[test]
    fn branching_dag_dirty_sets_do_not_touch_unrelated_branch() {
        let cfg = test_config();
        // Branch A: 1 (sketch) -> 2 (extrude) -> 5 (fillet)
        // Branch B: 10 (sketch) -> 11 (extrude)
        // Put in reverse order in document to test topological sorting
        let mut doc = PartDocument::new();
        doc.features = vec![
            FeatureNode {
                id: FeatureId(5),
                kind: FeatureKind::Fillet(FilletSpec {
                    target_solid: FeatureId(2),
                    edge: SemanticRef::EdgeByProvenance {
                        owner_feature: FeatureId(2),
                        role: TopoRole::SideWall(0),
                        local_id: 0,
                    },
                    radius_mm: 1.0,
                }),
            },
            FeatureNode {
                id: FeatureId(11),
                kind: FeatureKind::Extrude(ExtrudeSpec {
                    sketch: FeatureId(10),
                    base_solid: None,
                    attach_face: None,
                    height_mm: 15.0,
                    height_dim_name: None,
                    direction_sign: 1,
                }),
            },
            FeatureNode {
                id: FeatureId(2),
                kind: FeatureKind::Extrude(ExtrudeSpec {
                    sketch: FeatureId(1),
                    base_solid: None,
                    attach_face: None,
                    height_mm: 20.0,
                    height_dim_name: None,
                    direction_sign: 1,
                }),
            },
            dummy_sketch(10),
            dummy_sketch(1),
        ];

        validate_dag(&doc, &cfg).unwrap();

        let dirty_a = dirty_descendants(&doc, &[FeatureId(1)]).unwrap();
        assert_eq!(
            dirty_a,
            BTreeSet::from([FeatureId(1), FeatureId(2), FeatureId(5)])
        );
        assert!(!dirty_a.contains(&FeatureId(10)));
        assert!(!dirty_a.contains(&FeatureId(11)));

        let order_a = evaluation_order(&doc, &dirty_a).unwrap();
        assert_eq!(order_a, vec![FeatureId(1), FeatureId(2), FeatureId(5)]);

        let full = full_evaluation_order(&doc).unwrap();
        // Deterministic Kahn order with BTreeSet tie-breaking:
        // roots {1, 10} -> pop 1 -> ready {2, 10} -> pop 2 -> ready {5, 10} -> pop 5 -> pop 10 -> pop 11
        assert_eq!(
            full,
            vec![
                FeatureId(1),
                FeatureId(2),
                FeatureId(5),
                FeatureId(10),
                FeatureId(11)
            ]
        );
    }

    #[test]
    fn dag_rejects_cycle_and_dangling_dependency() {
        let cfg = test_config();
        let mut cyc = PartDocument::new();
        cyc.features = vec![
            FeatureNode {
                id: FeatureId(1),
                kind: FeatureKind::Fillet(FilletSpec {
                    target_solid: FeatureId(2),
                    edge: SemanticRef::EdgeByProvenance {
                        owner_feature: FeatureId(2),
                        role: TopoRole::SideWall(0),
                        local_id: 0,
                    },
                    radius_mm: 1.0,
                }),
            },
            FeatureNode {
                id: FeatureId(2),
                kind: FeatureKind::Fillet(FilletSpec {
                    target_solid: FeatureId(1),
                    edge: SemanticRef::EdgeByProvenance {
                        owner_feature: FeatureId(1),
                        role: TopoRole::SideWall(0),
                        local_id: 0,
                    },
                    radius_mm: 1.0,
                }),
            },
        ];
        assert!(matches!(
            validate_dag(&cyc, &cfg),
            Err(ParametricError::CycleDetected { .. })
        ));

        let mut dang = PartDocument::new();
        dang.features = vec![FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(99),
                base_solid: None,
                attach_face: None,
                height_mm: 10.0,
                height_dim_name: None,
                direction_sign: 1,
            }),
        }];
        assert!(matches!(
            validate_dag(&dang, &cfg),
            Err(ParametricError::DanglingDependency {
                feature_id: 2,
                missing_parent: 99
            })
        ));
    }
}
