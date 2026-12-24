//! Studio's primary mesh view. Decode once, keep the original package bytes,
//! and install a completed value only after the caller's final identity checks.
use adaptive_geom::ClusterDag;
use adaptive_geom::SourceMesh;
use live_link::{GlbImportReport, import_glb_mesh_with_report};

use crate::DesktopStudioApp;
use crate::background_actions::MAX_GLB_BYTES;
use crate::session::{ImportedMeshDoc, StoredMesh};

/// A hidden project document still needs to be decoded and validated, but
/// building its geometry would displace the saved view for no benefit.
pub(crate) struct PreparedMesh {
    doc: ImportedMeshDoc,
    dag: Option<ClusterDag>,
    label: String,
    report: Option<GlbImportReport>,
    pub(crate) triangles: usize,
}

impl PreparedMesh {
    /// Takes ownership of exactly the verified bytes, never a path to reopen.
    pub(crate) fn glb(name: String, bytes: Vec<u8>) -> Result<Self, String> {
        Self::prepare(
            ImportedMeshDoc {
                name,
                shown: true,
                mesh: StoredMesh::Glb(bytes),
            },
            || Ok(()),
        )
    }

    pub(crate) fn prepare(
        doc: ImportedMeshDoc,
        before_build: impl FnOnce() -> Result<(), String>,
    ) -> Result<Self, String> {
        let decoded;
        let (source, label, report) = match &doc.mesh {
            StoredMesh::Obj(source) => (source, format!("obj {}", doc.name), None),
            StoredMesh::Glb(bytes) => {
                if bytes.len() as u64 > MAX_GLB_BYTES {
                    return Err(format!("GLB exceeds the {} MiB limit", MAX_GLB_BYTES >> 20));
                }
                let (data, report) = import_glb_mesh_with_report(bytes)?;
                decoded = SourceMesh {
                    positions: data.positions,
                    normals: data.normals,
                    colors: data.colors,
                    indices: data.indices,
                    is_foliage: false,
                };
                (&decoded, format!("glb {}", data.name), Some(report))
            }
        };
        before_build()?;
        let triangles = source.indices.len();
        let dag = doc.shown.then(|| ClusterDag::build(source));
        Ok(Self {
            doc,
            dag,
            label,
            report,
            triangles,
        })
    }
}

fn coverage(report: &GlbImportReport) -> String {
    let mut parts = vec![format!(
        "primary 1/{} primitives in local metres",
        report.primitives
    )];
    let mut skipped = Vec::new();
    if report.meshes > 1 {
        skipped.push("other meshes");
    }
    if report.primary_instances != 1 || report.nodes > 1 {
        skipped.push("scene layout");
    }
    if report.transformed_nodes != 0 {
        skipped.push(if report.mirrored_nodes != 0 {
            "transforms including reflection"
        } else {
            "transforms"
        });
    }
    if report.non_triangle_primitives > 0 {
        skipped.push("non-triangles");
    }
    if !report.omitted_attributes.is_empty() {
        skipped.push("extra attributes");
    }
    if report.color_alpha_omitted {
        skipped.push("vertex alpha");
    }
    if report.materials != 0 {
        skipped.push("materials");
    }
    if report.textures != 0 || report.images != 0 {
        skipped.push("textures");
    }
    if report.external_images != 0 || report.external_buffers != 0 {
        skipped.push("external files");
    }
    if report.skins != 0 || report.morph_targets != 0 || report.animations != 0 {
        skipped.push("deformation or animation");
    }
    if report.extensions != 0 || report.extra_chunks != 0 {
        skipped.push("extensions or extra chunks");
    }
    if !skipped.is_empty() {
        parts.push(format!("omitted {}", skipped.join(", ")));
    }
    if report.computed_normals {
        parts.push("generated normals".into());
    }
    if report.default_colors {
        parts.push("default colors".into());
    }
    parts.join(" · ")
}

impl DesktopStudioApp {
    /// Coverage of the current GLB document, even if the viewport has switched
    /// away from it. Its original bytes are still used for save and packaging.
    pub fn imported_glb_report(&self) -> Option<&GlbImportReport> {
        self.imported_mesh.as_ref()?.glb_report.as_ref()
    }

    pub(crate) fn append_glb_notice(&mut self) {
        if let Some(report) = self.imported_glb_report() {
            let notice = coverage(report);
            self.mode_status.push_str(" · ");
            self.mode_status.push_str(&notice);
        }
    }

    /// Preserve an unrelated status if the user continued editing or a project
    /// is being restored. The report travels with the mesh independently.
    pub(crate) fn install_imported_mesh(&mut self, mesh: PreparedMesh, announce: bool) {
        let PreparedMesh {
            doc,
            dag,
            label,
            report,
            triangles,
        } = mesh;
        let name = doc.name;
        match doc.mesh {
            StoredMesh::Obj(source) => {
                self.imported_glb_bytes = None;
                self.cli_glb_input = None;
                self.imported_mesh_source = Some((name.clone(), source));
                self.cli_obj_input = Some(name.clone());
            }
            StoredMesh::Glb(bytes) => {
                self.imported_mesh_source = None;
                self.cli_obj_input = None;
                self.imported_glb_bytes = Some(bytes);
                self.cli_glb_input = Some(name.clone());
            }
        }
        if let Some(dag) = dag {
            let status = if announce {
                format!("{label} ({triangles} tris)")
            } else {
                self.mode_status.clone()
            };
            self.activate_imported_dag(dag, false, status);
        }
        self.note_imported_mesh(name, doc.shown, report);
        if announce {
            self.append_glb_notice();
        }
    }
}
