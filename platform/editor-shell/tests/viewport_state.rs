use editor_shell::viewport_state::{
    InteractiveObjectTransform, OrbitCameraState, TransformGizmoMode, ViewportAovMode,
    ViewportInspectorState, ViewportMaterialEdit, ViewportQualityMode,
};

#[test]
fn orbit_camera_smooth_damping_and_basis_work() {
    let mut cam = OrbitCameraState::default();
    let (eye0, fwd0, _, _) = cam.basis();
    assert!(eye0[2] > 0.0);
    assert!(fwd0[2] < 0.0);

    cam.orbit_smooth(0.5, 0.2);
    cam.pan_smooth(40.0, -20.0);
    cam.zoom_smooth(0.75);
    assert!(cam.is_settling());

    for _ in 0..32 {
        cam.step_smooth(1.0 / 60.0);
    }
    let (eye1, _, _, _) = cam.basis();
    assert_ne!(eye0, eye1);
}

#[test]
fn transform_3x4_matrix_encodes_trs_cleanly() {
    let mut tr = InteractiveObjectTransform::new(7, "HeroSphere", 2);
    tr.translation = [1.5, 2.0, -3.0];
    tr.scale = [2.0, 3.0, 4.0];
    let m = tr.to_row_major_3x4();
    assert!((m[0] - 2.0).abs() < 1e-6);
    assert!((m[3] - 1.5).abs() < 1e-6);
    assert!((m[5] - 3.0).abs() < 1e-6);
    assert!((m[7] - 2.0).abs() < 1e-6);
    assert!((m[10] - 4.0).abs() < 1e-6);
    assert!((m[11] - (-3.0)).abs() < 1e-6);
}

#[test]
fn inspector_state_cycles_modes_and_resets_accumulation_only_on_edits() {
    let mut st = ViewportInspectorState::default();
    assert_eq!(st.quality_mode, ViewportQualityMode::Preview);
    assert_eq!(st.aov_mode, ViewportAovMode::Beauty);
    assert_eq!(st.gizmo_mode, TransformGizmoMode::Translate);

    st.quality_mode = st.quality_mode.next();
    assert_eq!(st.quality_mode, ViewportQualityMode::PathTraced);
    st.aov_mode = st.aov_mode.next();
    assert_eq!(st.aov_mode, ViewportAovMode::Albedo);
    st.aov_mode = st.aov_mode.next();
    assert_eq!(st.aov_mode, ViewportAovMode::Normal);

    st.accum.accumulated_spp = 8;
    st.accum_dirty = false;
    st.selected_object_id = Some(1);
    st.selected_transform = Some(InteractiveObjectTransform::new(1, "GoldSphere", 1));
    st.selected_material = Some(ViewportMaterialEdit::default());

    st.mark_scene_transform_changed();
    assert!(st.scene_tlas_dirty);
    assert!(st.accum_dirty);
    assert_eq!(st.accum.accumulated_spp, 0);

    let props = st.inspector_properties();
    assert!(props.iter().any(|p| p.key == "viewport.quality_mode"));
    assert!(props.iter().any(|p| p.key == "transform.tx"));
    assert!(props.iter().any(|p| p.key == "material.roughness"));
}
