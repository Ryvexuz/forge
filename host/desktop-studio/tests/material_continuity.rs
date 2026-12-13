//! Passing controls for the material_continuity acceptance example.
#[path = "material_continuity/fixture.rs"]
mod fixture;

#[test]
fn explicit_preview_refresh_uses_the_new_source() {
    let (source, _, refreshed) = fixture::preview();
    fixture::compare(&source, &refreshed).unwrap();
}

#[test]
fn graph_paint_undo_redo_and_unchanged_glb_agree() {
    let dir = fixture::scratch();
    let mut app = desktop_studio::DesktopStudioApp::new();
    let (_, painted) = fixture::author(&mut app, &dir);
    let mut decoded = fixture::export(&mut app, &dir.join("redo.glb")).unwrap();
    fixture::compare(&painted, &decoded).unwrap();

    // A single changed alpha bit must be visible to the comparison.
    decoded[3] ^= 1;
    assert!(fixture::compare(&painted, &decoded).is_err());
}
