//! DXF R12 blueprints through `assemblies_drawings`.
//!
//! OCCT bodies go through `generate_occt_drawing_dxf` (exact projected lines, arcs and circles,
//! hidden lines from the `RustHybridHlrProjector`). Faceted bodies become a pure-Rust planar
//! `brep_kernel` solid with exact straight edges; mesh bodies use the projector's crease and
//! silhouette fallback. Both then share `generate_orthographic_drawing` and `export_dxf_r12`, so
//! every kernel produces the same R12 layout (one orthographic view per requested `ViewKind`).

use assemblies_drawings::{
    Assembly, BrepMeshData, OcctProjectionOptions, PartId, PartShape, RigidPart, Se3,
    SolverOptions, ViewKind, export_dxf_r12, generate_occt_drawing_dxf,
    generate_orthographic_drawing, solve_assembly,
};

use crate::error::{ErrorCode, ModelError};
use crate::kernel::{Body, faceted};
use crate::preview::View;

fn derr(e: impl std::fmt::Display) -> ModelError {
    ModelError::new(ErrorCode::ExportError, format!("DXF drawing: {e}"))
        .with_hint("check that the part is a valid closed solid (inspect what=lint)")
}

/// The drawing view for a preview view name.
pub fn view_kind(v: View) -> ViewKind {
    match v {
        View::Front => ViewKind::Front,
        View::Top => ViewKind::Top,
        View::Right => ViewKind::Right,
        View::Iso => ViewKind::Iso,
    }
}

/// ASCII DXF R12 bytes for `body` with one orthographic view per entry of `views`.
pub fn dxf_bytes(body: &Body, views: &[View], title: &str) -> Result<Vec<u8>, ModelError> {
    if views.is_empty() {
        return Err(derr("at least one view is required"));
    }
    let kinds: Vec<ViewKind> = views.iter().copied().map(view_kind).collect();
    let title = if title.trim().is_empty() {
        "part"
    } else {
        title
    };
    let text = match body {
        Body::Occt(s) => {
            generate_occt_drawing_dxf(s, &kinds, title, &OcctProjectionOptions::default())
                .map_err(derr)?
                .1
        }
        Body::Faceted(m) => {
            let solid = faceted::mesh_to_solid(m, &faceted::faceted_config()?)?;
            let shape = PartShape::from_brep_solid(&solid).map_err(derr)?;
            single_part_dxf(shape, &kinds, title)?
        }
        Body::Mesh(m) => {
            let (verts, tris) = m.to_triangles();
            let vertices = verts.iter().map(|v| [v.x, v.y, v.z]).collect();
            let triangles = tris
                .iter()
                .map(|t| {
                    let idx = |i: usize| u32::try_from(i).map_err(|_| derr("mesh is too large"));
                    Ok([idx(t[0])?, idx(t[1])?, idx(t[2])?])
                })
                .collect::<Result<Vec<_>, ModelError>>()?;
            let data = BrepMeshData::from_mesh(vertices, triangles).map_err(derr)?;
            single_part_dxf(PartShape::BrepMesh(data), &kinds, title)?
        }
    };
    Ok(text.into_bytes())
}

fn single_part_dxf(
    shape: PartShape,
    views: &[ViewKind],
    title: &str,
) -> Result<String, ModelError> {
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: title.to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape,
    })
    .map_err(derr)?;
    let solved = solve_assembly(&asm, &SolverOptions::default()).map_err(derr)?;
    let sheet = generate_orthographic_drawing(&solved, views, title).map_err(derr)?;
    export_dxf_r12(&sheet).map_err(derr)
}
