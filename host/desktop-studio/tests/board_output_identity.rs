//! The exported board must retain the edited pins, copper and loads. All pad
//! drawings here are synthetic and do not qualify any named footprint.

mod scratch;

use std::{
    fs,
    path::{Path, PathBuf},
};

use desktop_studio::{
    DesktopStudioApp as App, eda_board_doc::EdaBoardDocument as Board,
    path_requests::AuthoringPathKind as Action, studio_shell::StudioId,
};

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        Self(scratch::create_dir(
            foundation::native::resolve_scratch_dir(None),
            "pcb-output",
        ))
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(app: &mut App, action: Action, path: &Path) -> Result<(), String> {
    app.open_path_request(action, path.display().to_string());
    app.submit_path_request().map(|_| ())
}

#[test]
fn export_rejects_a_swapped_pin_index_until_explicit_resynchronization() {
    let files = Files::new();
    let mut doc = Board::reference_regulator_sensor_board().unwrap();
    doc.route().unwrap();
    let good = doc.run_drc().unwrap();
    assert!(good.passed);
    let expected = doc.board.netlist.clone();
    let [a, b] = [&expected.nets[0], &expected.nets[1]];
    doc.board.netlist.pin_to_net.insert(a.pins[0].clone(), b.id);
    doc.board.netlist.pin_to_net.insert(b.pins[0].clone(), a.id);
    let swapped = doc.board.clone();

    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Eda);
    app.set_eda_board_doc(Some(doc.clone()));
    let dest = files.0.join("unpublished");
    let selection = app.workspace.context.selected_uri.clone();
    let err = request(&mut app, Action::ExportEdaGerber, &dest).unwrap_err();
    assert!(err.contains("out of sync"), "{err}");
    assert!(!dest.exists());
    assert_eq!(app.workspace.context.selected_uri, selection);
    let live = app.eda_board_doc().unwrap();
    assert_eq!(live.board, swapped);
    assert_eq!(live.last_drc_report.as_ref(), Some(&good));

    let err = doc.validate_for_fab().unwrap_err();
    assert!(err.contains("out of sync"), "{err}");
    assert_eq!(doc.board, swapped);
    assert_eq!(doc.last_erc_passed, Some(true));
    assert!(doc.last_drc_report.is_none());

    let mut by_drc = doc.clone();
    assert_eq!(by_drc.run_drc().unwrap(), good);
    assert_eq!(by_drc.board.netlist, expected);
    assert_eq!(doc.compile_netlist().unwrap(), expected);
    assert_eq!(doc.validate_for_fab().unwrap(), good);
    doc.export_fab_bundle(&dest).unwrap();
    assert!(dest.join("board.bspcb2").is_file());
}
