//! Regenerated drawings driven by parametric CAD sessions and general B-rep solids.
//!
//! - [`ExtrusionPart`] + [`RegeneratedDrawing`] preserve the strict rectangular-cap
//!   extrusion contract used by legacy cap-mated plate assemblies.
//! - [`BrepPart`] + [`RegeneratedBrepDrawing`] lift the box-only limit so arbitrary
//!   regenerated solids (revolved cylinders, filleted brackets, skewed prisms, bosses,
//!   general [`PartShape::BrepMesh`]) regenerate cleanly into orthographic views with
//!   exact projected `ARC`/`CIRCLE` entities and `HIDDEN` lines in DXF R12.

use crate::{
    AsmError, Assembly, BrepMeshData, DrawingProjector, DrawingSheet, LocalDatum, Mate, MateId,
    MateKind, PartId, PartShape, RigidPart, RustHybridHlrProjector, Se3, SolvedAssembly,
    SolverOptions, ViewKind, export_dxf_r12, generate_orthographic_drawing,
    generate_orthographic_drawing_with_projector, solve_assembly,
};
use brep_kernel::brep::{CurveGeom, SurfaceGeom, TopoRole};
use parametric_cad::{
    features::resolve_semantic_face,
    model::{FeatureId, FeatureKind, PartDocument, SemanticRef},
    transaction::PartSession,
};
use std::collections::BTreeMap;

pub struct ExtrusionPart<'a> {
    pub id: PartId,
    pub name: &'a str,
    pub session: &'a PartSession,
    pub feature: FeatureId,
    pub grounded: bool,
    pub initial_pose: Se3,
}

/// Align the end cap of one part with the start cap of the next.
/// A positive offset places a gap along the first part's local +Z axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapMate {
    pub id: MateId,
    pub from: PartId,
    pub to: PartId,
    pub gap_mm: f64,
}

fn invalid(detail: impl Into<String>) -> AsmError {
    AsmError::InvalidInput {
        context: "regenerated drawing".into(),
        detail: detail.into(),
    }
}

impl ExtrusionPart<'_> {
    fn geometry(&self) -> Result<(RigidPart, [LocalDatum; 2]), AsmError> {
        let doc = self.session.document();
        let solid = self
            .session
            .final_solid()
            .ok_or_else(|| invalid("missing final solid"))?;
        if !matches!(
            doc.feature(self.feature).map(|node| &node.kind),
            Some(FeatureKind::Extrude(_))
        ) || solid.vertices().len() != 8
            || solid.faces().len() != 6
            || solid.edges().len() != 12
            || !solid
                .edges()
                .iter()
                .all(|e| matches!(e.curve, CurveGeom::Line { .. }))
            || !solid
                .faces()
                .iter()
                .all(|f| f.inner_loops.is_empty() && matches!(f.surface, SurfaceGeom::Plane { .. }))
        {
            return Err(invalid("expected a rectangular extrusion"));
        }
        let mut min = [f64::INFINITY; 3];
        let mut max = [f64::NEG_INFINITY; 3];
        for vertex in solid.vertices() {
            for i in 0..3 {
                min[i] = min[i].min(vertex.point[i]);
                max[i] = max[i].max(vertex.point[i]);
            }
        }
        let shape = PartShape::Box { min, max };
        shape.validate()?;
        // Re-solving a sketch can leave nominally aligned vertices a few ulps
        // apart. Keep the eight corner neighborhoods disjoint even on thin parts.
        let cfg = self.session.config();
        let tol = (0..3)
            .map(|i| (max[i] - min[i]) * 0.25)
            .fold(cfg.sketch_residual_tol.min(cfg.length_tol_mm), f64::min);
        for x in [min[0], max[0]] {
            for y in [min[1], max[1]] {
                for z in [min[2], max[2]] {
                    if !solid.vertices().iter().any(|v| {
                        (v.point[0] - x).abs() <= tol
                            && (v.point[1] - y).abs() <= tol
                            && (v.point[2] - z).abs() <= tol
                    }) {
                        return Err(invalid("expected all eight axis-aligned corners"));
                    }
                }
            }
        }
        let cap = |role, z: f64| {
            let reference = SemanticRef::FaceByProvenance {
                owner_feature: self.feature,
                role,
                local_id: 0,
            };
            let handle = resolve_semantic_face(solid, &reference, self.feature)
                .map_err(|e| invalid(e.to_string()))?;
            let face = solid.face(handle).map_err(|e| invalid(e.to_string()))?;
            let SurfaceGeom::Plane { origin, normal, .. } = face.surface else {
                return Err(invalid("missing planar cap"));
            };
            if (origin[2] - z).abs() > tol || normal[2].abs() != 1.0 {
                return Err(invalid("expected extrusion along positive Z"));
            }
            LocalDatum::with_ref(
                [(min[0] + max[0]) * 0.5, (min[1] + max[1]) * 0.5, z],
                [0.0, 0.0, 1.0],
                [1.0, 0.0, 0.0],
            )
        };
        let datums = [
            cap(TopoRole::CapStart, min[2])?,
            cap(TopoRole::CapEnd, max[2])?,
        ];
        Ok((
            RigidPart {
                id: self.id,
                name: self.name.into(),
                grounded: self.grounded,
                initial_pose: self.initial_pose,
                shape,
            },
            datums,
        ))
    }
}

#[derive(PartialEq)]
struct Source {
    assembly: Assembly,
    documents: BTreeMap<PartId, (FeatureId, PartDocument)>,
}

impl Source {
    fn bind(parts: &[ExtrusionPart<'_>], mates: &[CapMate]) -> Result<Self, AsmError> {
        let mut documents = BTreeMap::new();
        let mut caps = BTreeMap::new();
        let mut assembly = Assembly::new();
        for part in parts {
            let (rigid, datums) = part.geometry()?;
            assembly.add_part(rigid)?;
            caps.insert(part.id, datums);
            documents.insert(part.id, (part.feature, part.session.document().clone()));
        }
        for m in mates {
            let a = caps
                .get(&m.from)
                .ok_or_else(|| invalid("missing end cap part"))?;
            let b = caps
                .get(&m.to)
                .ok_or_else(|| invalid("missing start cap part"))?;
            assembly.add_mate(Mate {
                id: m.id,
                part_a: m.from,
                part_b: m.to,
                kind: MateKind::Slider {
                    datum_a: a[1],
                    datum_b: b[0],
                    offset_mm: Some(m.gap_mm),
                },
            })?;
        }
        Ok(Self {
            assembly,
            documents,
        })
    }
}

/// Immutable solved snapshot. Export requires the current source bindings.
pub struct RegeneratedDrawing {
    source: Source,
    solved: SolvedAssembly,
    sheet: DrawingSheet,
}

impl RegeneratedDrawing {
    pub fn build(
        parts: &[ExtrusionPart<'_>],
        mates: &[CapMate],
        views: &[ViewKind],
        title: &str,
    ) -> Result<Self, AsmError> {
        let source = Source::bind(parts, mates)?;
        let solved = solve_assembly(&source.assembly, &SolverOptions::default())?;
        let sheet = generate_orthographic_drawing(&solved, views, title)?;
        Ok(Self {
            source,
            solved,
            sheet,
        })
    }

    pub fn solved(&self) -> &SolvedAssembly {
        &self.solved
    }
    pub fn sheet(&self) -> &DrawingSheet {
        &self.sheet
    }

    pub fn export_current(
        &self,
        parts: &[ExtrusionPart<'_>],
        mates: &[CapMate],
    ) -> Result<String, AsmError> {
        if self.source != Source::bind(parts, mates)? {
            return Err(invalid("stale drawing source, regenerate before export"));
        }
        export_dxf_r12(&self.sheet)
    }
}

/// Converts any regenerated `PartSession` solid (extrusion, revolve, cylinder, fillet, chamfer,
/// boss, or general B-rep) into an exact [`PartShape::BrepMesh`] with analytic curves and surfaces.
pub fn part_shape_from_session(session: &PartSession) -> Result<PartShape, AsmError> {
    let solid = session
        .final_solid()
        .ok_or_else(|| invalid("missing final solid in PartSession"))?;
    PartShape::from_brep_solid(solid)
}

/// Geometry source for a general regenerated drawing part.
pub enum BrepPartSource<'a> {
    /// Live regenerated parametric `PartSession` (any feature tree: extrude, revolve, fillet, boss, etc.).
    Session(&'a PartSession),
    /// Direct `PartShape` (`Box`, `Cylinder`, or `BrepMesh` e.g. from `OcctShape`).
    Shape(&'a PartShape),
    /// Direct `BrepMeshData` with analytic curves and surfaces.
    Mesh(&'a BrepMeshData),
}

/// A rigid assembly part backed by a general B-rep or parametric session (no box-only limit).
pub struct BrepPart<'a> {
    pub id: PartId,
    pub name: &'a str,
    pub source: BrepPartSource<'a>,
    pub grounded: bool,
    pub initial_pose: Se3,
}

impl<'a> BrepPart<'a> {
    pub fn from_session(
        id: PartId,
        name: &'a str,
        session: &'a PartSession,
        grounded: bool,
        initial_pose: Se3,
    ) -> Self {
        Self {
            id,
            name,
            source: BrepPartSource::Session(session),
            grounded,
            initial_pose,
        }
    }

    pub fn from_shape(
        id: PartId,
        name: &'a str,
        shape: &'a PartShape,
        grounded: bool,
        initial_pose: Se3,
    ) -> Self {
        Self {
            id,
            name,
            source: BrepPartSource::Shape(shape),
            grounded,
            initial_pose,
        }
    }

    fn resolve(&self) -> Result<(RigidPart, Option<PartDocument>), AsmError> {
        let (shape, doc) = match self.source {
            BrepPartSource::Session(session) => (
                part_shape_from_session(session)?,
                Some(session.document().clone()),
            ),
            BrepPartSource::Shape(shape) => {
                shape.validate()?;
                (shape.clone(), None)
            }
            BrepPartSource::Mesh(mesh) => {
                mesh.validate()?;
                (PartShape::BrepMesh(mesh.clone()), None)
            }
        };
        Ok((
            RigidPart {
                id: self.id,
                name: self.name.into(),
                grounded: self.grounded,
                initial_pose: self.initial_pose,
                shape,
            },
            doc,
        ))
    }
}

#[derive(PartialEq)]
struct BrepSourceSnapshot {
    assembly: Assembly,
    documents: BTreeMap<PartId, PartDocument>,
}

impl BrepSourceSnapshot {
    fn bind(parts: &[BrepPart<'_>], mates: &[Mate]) -> Result<Self, AsmError> {
        let mut assembly = Assembly::new();
        let mut documents = BTreeMap::new();
        for part in parts {
            let (rigid, doc) = part.resolve()?;
            assembly.add_part(rigid)?;
            if let Some(doc) = doc {
                documents.insert(part.id, doc);
            }
        }
        for mate in mates {
            assembly.add_mate(mate.clone())?;
        }
        Ok(Self {
            assembly,
            documents,
        })
    }
}

/// Immutable solved snapshot for general B-rep / parametric regenerated drawings.
///
/// Supports arbitrary `PartShape::BrepMesh`, `Cylinder`, `Box`, and regenerated `PartSession`
/// solids with staleness detection on export.
pub struct RegeneratedBrepDrawing {
    source: BrepSourceSnapshot,
    solved: SolvedAssembly,
    sheet: DrawingSheet,
}

impl RegeneratedBrepDrawing {
    pub fn build(
        parts: &[BrepPart<'_>],
        mates: &[Mate],
        views: &[ViewKind],
        title: &str,
    ) -> Result<Self, AsmError> {
        Self::build_with_projector(
            parts,
            mates,
            views,
            title,
            &RustHybridHlrProjector::default(),
        )
    }

    pub fn build_with_projector(
        parts: &[BrepPart<'_>],
        mates: &[Mate],
        views: &[ViewKind],
        title: &str,
        projector: &dyn DrawingProjector,
    ) -> Result<Self, AsmError> {
        let source = BrepSourceSnapshot::bind(parts, mates)?;
        let solved = solve_assembly(&source.assembly, &SolverOptions::default())?;
        let sheet = generate_orthographic_drawing_with_projector(&solved, views, title, projector)?;
        Ok(Self {
            source,
            solved,
            sheet,
        })
    }

    pub fn solved(&self) -> &SolvedAssembly {
        &self.solved
    }

    pub fn sheet(&self) -> &DrawingSheet {
        &self.sheet
    }

    pub fn export_current(
        &self,
        parts: &[BrepPart<'_>],
        mates: &[Mate],
    ) -> Result<String, AsmError> {
        if self.source != BrepSourceSnapshot::bind(parts, mates)? {
            return Err(invalid("stale drawing source, regenerate before export"));
        }
        export_dxf_r12(&self.sheet)
    }
}
