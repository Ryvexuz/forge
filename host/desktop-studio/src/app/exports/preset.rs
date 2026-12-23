use std::path::{Path, PathBuf};

use adaptive_geom::{ParametricSolidKind, SourceMesh};
use live_link::export_binary_stl_bytes;

use super::{write_scratch_bytes, write_scratch_text};
use crate::modes_ui::resolve_scratch_file;
use crate::path_requests::{check_parent_folder, check_writable_target, write_bytes_atomic};
use crate::studio_shell::StudioMode;
use crate::{DesktopStudioApp, cad_workspace, capability_pipeline};

impl DesktopStudioApp {
    /// Exports the active CAD solid to STEP AP214 at a chosen path and publishes to `LiveDocument`.
    pub fn export_cad_step_to_path(
        &mut self,
        out_path: &Path,
    ) -> Result<(PathBuf, String), String> {
        self.export_cad_step_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_cad_step_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        self.workspace.switch_mode(StudioMode::Cad);
        let res = capability_pipeline::execute_real_cad_solid(
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        let uri = format!("cad://exports/{}.step", res.part_id);
        write_bytes_atomic(
            out_path,
            res.step_text.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        let out_path = out_path.to_path_buf();
        self.workspace.context.selected_uri = Some(uri.clone());
        self.last_step_export_path = Some(out_path.clone());
        self.mode_status = format!(
            "STEP {} ({}B, {} faces)",
            uri,
            res.step_text.len(),
            res.face_count
        );
        Ok((out_path, res.step_text))
    }

    /// Exports the active CAD solid to STEP AP214 via real `brep-kernel`, converts physical bounds
    /// through `SpatialFrame::cad_brep()` -> `SpatialFrame::rigid_body()`, writes to scratch, and publishes to `LiveDocument`.
    pub fn export_cad_step_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        self.workspace.switch_mode(StudioMode::Cad);
        let res = capability_pipeline::execute_real_cad_solid(
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        let uri = format!("cad://exports/{}.step", res.part_id);
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_text(&format!("{}.step", res.part_id), &res.step_text)?;
        self.last_step_export_path = Some(out_path.clone());
        self.mode_status = format!(
            "STEP {} ({}B, {} faces)",
            uri,
            res.step_text.len(),
            res.face_count
        );
        Ok((out_path, res.step_text))
    }

    /// Exports the active CAD parametric solid to a binary `.stl` file at a chosen path and `AssetDb`.
    pub fn export_cad_stl_to_path(&mut self, out_path: &Path) -> Result<(PathBuf, usize), String> {
        self.export_cad_stl_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_cad_stl_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, usize), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let cad = &mut self.workspace.interactive.cad;
        let kind = match cad.solid_kind_idx % 3 {
            0 => ParametricSolidKind::FilletedBracket,
            1 => ParametricSolidKind::FlangedPlate,
            _ => ParametricSolidKind::ChamferedBlock,
        };
        let mesh = SourceMesh::parametric_solid(kind, cad.dims_m, cad.fillet_r_m, 6)?;
        let tri_count = mesh.indices.len();
        let solid_name = cad.solid_name();
        let stl = export_binary_stl_bytes(solid_name, &mesh.positions, &mesh.indices)?;
        write_bytes_atomic(out_path, &stl, create_missing_parents, allow_overwrite)?;
        let byte_len = stl.len();
        cad.last_stl_bytes = byte_len;
        cad.last_tri_count = tri_count;

        let uri = format!("cad://mfg/{solid_name}.stl");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "binary_stl".into());
        meta.insert("tris".into(), tri_count.to_string());
        self.workspace
            .context
            .doc
            .db
            .upsert(&uri, asset_db::AssetKind::Generic, stl, meta);
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!("STL {} ({byte_len}B)", uri);
        Ok((out_path.to_path_buf(), byte_len))
    }

    /// Exports the active CAD parametric solid to a binary `.stl` file inside scratch and `AssetDb`.
    pub fn export_cad_stl_to_scratch(&mut self) -> Result<(PathBuf, usize), String> {
        let solid_name = self.workspace.interactive.cad.solid_name().to_owned();
        let out_path = resolve_scratch_file(&format!("{solid_name}.stl"));
        self.export_cad_stl_to_path(&out_path)
    }

    /// Exports the active CAD parametric solid as backplot-verified 2.5D RS-274 CNC G-code
    /// to a chosen path and `AssetDb`.
    pub fn export_cad_gcode_to_path(
        &mut self,
        out_path: &Path,
    ) -> Result<(PathBuf, String), String> {
        self.export_cad_gcode_to_path_with_options(out_path, true, true)
    }

    pub(crate) fn export_cad_gcode_to_path_with_options(
        &mut self,
        out_path: &Path,
        create_missing_parents: bool,
        allow_overwrite: bool,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        check_parent_folder(out_path, create_missing_parents)?;
        check_writable_target(out_path)?;
        let (uri, gcode, backplot) = capability_pipeline::execute_real_cad_gcode(
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
        )?;
        write_bytes_atomic(
            out_path,
            gcode.as_bytes(),
            create_missing_parents,
            allow_overwrite,
        )?;
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "GCODE {} ({}B, {} cuts, gouges={})",
            uri,
            gcode.len(),
            backplot.cut_move_count,
            backplot.gouge_count
        );
        Ok((out_path.to_path_buf(), gcode))
    }

    /// Exports the active CAD parametric solid as backplot-verified 2.5D RS-274 CNC G-code
    /// via `domains/cad/cam` into scratch and `AssetDb`.
    pub fn export_cad_gcode_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        let part_name = self.workspace.interactive.cad.solid_name().to_owned();
        let out_path = resolve_scratch_file(&format!("{part_name}.nc"));
        self.export_cad_gcode_to_path(&out_path)
    }

    /// Additive OCCT B-rep mode: exports STEP AP214 for an explicit
    /// [`cad_workspace::OcctBrepPreset`] into scratch and `LiveDocument`, and installs the
    /// matching live [`cad_workspace::CadWorkspace`] so the exported part persists in saved
    /// project sessions.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_step_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let res = capability_pipeline::execute_occt_brep_cad_solid(
            preset,
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        let ws = cad_workspace::CadWorkspace::from_occt_brep_preset(
            preset,
            &self.workspace.interactive.cad,
        )?;
        let out_path = write_scratch_text(&format!("{}.step", res.part_id), &res.step_text)?;
        self.set_cad_workspace(ws);
        self.workspace.switch_mode(StudioMode::Cad);
        let uri = format!("cad://exports/{}.step", res.part_id);
        self.workspace.context.selected_uri = Some(uri.clone());
        self.last_step_export_path = Some(out_path.clone());
        self.mode_status = format!(
            "OCCT STEP {} ({}B, {} faces)",
            uri,
            res.step_text.len(),
            res.face_count
        );
        Ok((out_path, res.step_text))
    }

    /// Additive OCCT B-rep mode: exports binary STL for an explicit
    /// [`cad_workspace::OcctBrepPreset`] with explicit [`cad_workspace::StlExportOptions`]
    /// into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_stl_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        opts: cad_workspace::StlExportOptions,
    ) -> Result<(PathBuf, usize), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(preset, cad)?;
        let stl_art = cad_ws.export_stl_with_options(opts)?;
        let tri_count = stl_art.triangle_count;
        let solid_name = stl_art.part_id;
        let stl = stl_art.stl_bytes;
        let byte_len = stl.len();
        cad.last_stl_bytes = byte_len;
        cad.last_tri_count = tri_count;
        cad.last_vert_count = stl_art.vertex_count;

        let uri = format!("cad://mfg/{solid_name}.stl");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "binary_stl".into());
        meta.insert("engine".into(), "brep-kernel::occt_native".into());
        meta.insert("unit".into(), stl_art.coord_frame.unit_tag().into());
        meta.insert("up_axis".into(), stl_art.coord_frame.up_axis_tag().into());
        meta.insert("verts".into(), stl_art.vertex_count.to_string());
        meta.insert("tris".into(), tri_count.to_string());
        meta.insert(
            "signed_volume_mm3".into(),
            format!("{:.6}", stl_art.signed_volume_mm3),
        );
        self.workspace
            .context
            .doc
            .db
            .upsert(&uri, asset_db::AssetKind::Generic, stl.clone(), meta);
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_bytes(&format!("{solid_name}.stl"), &stl)?;
        self.mode_status = format!("OCCT STL {} ({byte_len}B)", uri);
        Ok((out_path, byte_len))
    }

    /// Additive OCCT B-rep mode: exports an orthographic DXF R12 engineering drawing for an
    /// explicit [`cad_workspace::OcctBrepPreset`] into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_dxf_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(
            preset,
            &self.workspace.interactive.cad,
        )?;
        let dxf_art = cad_ws.export_dxf_r12(
            &[
                assemblies_drawings::ViewKind::Top,
                assemblies_drawings::ViewKind::Front,
                assemblies_drawings::ViewKind::Right,
            ],
            &assemblies_drawings::OcctProjectionOptions::default(),
        )?;
        let solid_name = dxf_art.part_id;
        let uri = format!("cad://drawings/{solid_name}.dxf");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "DXF-R12".into());
        meta.insert("engine".into(), "assemblies-drawings".into());
        meta.insert("unit".into(), "mm".into());
        meta.insert("views".into(), dxf_art.sheet.views.len().to_string());
        self.workspace.context.doc.db.upsert(
            &uri,
            asset_db::AssetKind::Generic,
            dxf_art.dxf_text.as_bytes().to_vec(),
            meta,
        );
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_text(&format!("{solid_name}.dxf"), &dxf_art.dxf_text)?;
        self.mode_status = format!("OCCT DXF {} ({}B)", uri, dxf_art.dxf_text.len());
        Ok((out_path, dxf_art.dxf_text))
    }

    /// Additive OCCT B-rep mode: exports backplot-verified RS-274 CNC G-code for an explicit
    /// [`cad_workspace::OcctBrepPreset`] into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_gcode_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        cam_mode: cad_workspace::CamPlanMode,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let (uri, gcode, backplot) = capability_pipeline::execute_occt_brep_cad_gcode(
            preset,
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            cam_mode,
        )?;
        let part_name = preset.name();
        let out_path = write_scratch_text(&format!("{part_name}.nc"), &gcode)?;
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "OCCT GCODE {} ({}B, {} cuts, gouges={})",
            uri,
            gcode.len(),
            backplot.cut_move_count,
            backplot.gouge_count
        );
        Ok((out_path, gcode))
    }

    /// Additive OCCT B-rep mode: generates and publishes all five single-truth deliverables
    /// (VisBuffer, STL, STEP AP214, DXF R12, CAM G-code + backplot) from ONE `CadWorkspace`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_bundle_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        stl_opts: cad_workspace::StlExportOptions,
        cam_mode: cad_workspace::CamPlanMode,
    ) -> Result<cad_workspace::CadAllDeliverables, String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(preset, cad)?;
        let cam_opts = cad_ws.recommended_cam_options()?;
        let deliverables = cad_ws.generate_all_deliverables_with_options(
            &[
                assemblies_drawings::ViewKind::Top,
                assemblies_drawings::ViewKind::Front,
                assemblies_drawings::ViewKind::Right,
            ],
            &assemblies_drawings::OcctProjectionOptions::default(),
            &cam_opts,
            stl_opts,
            cam_mode,
        )?;
        cad_ws.publish_deliverables(
            &deliverables,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        cad.apply_real_brep_metrics(
            deliverables.counts.faces as usize,
            deliverables.stl.vertex_count,
            deliverables.stl.triangle_count,
            deliverables.step.step_text.len(),
        );
        cad.last_stl_bytes = deliverables.stl.stl_bytes.len();
        cad.last_gcode_bytes = deliverables.cam.plan.gcode.len();
        self.workspace.switch_mode(StudioMode::Cad);

        let part_id = &deliverables.part_id;
        let step_path =
            write_scratch_text(&format!("{part_id}.step"), &deliverables.step.step_text)?;
        let _ = write_scratch_bytes(&format!("{part_id}.stl"), &deliverables.stl.stl_bytes)?;
        let _ = write_scratch_text(&format!("{part_id}.dxf"), &deliverables.dxf.dxf_text)?;
        let _ = write_scratch_text(&format!("{part_id}.nc"), &deliverables.cam.plan.gcode)?;
        self.last_step_export_path = Some(step_path);
        let uri = format!("cad://exports/{part_id}.step");
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "OCCT BUNDLE {part_id} ({} faces, {} tris, gouges={})",
            deliverables.counts.faces,
            deliverables.stl.triangle_count,
            deliverables.cam.backplot.gouge_count
        );
        Ok(deliverables)
    }
}
