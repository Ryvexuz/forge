//! Distinguish the editable Sim documents, fixed suite inputs and the
//! standalone control study by reading the data each actually publishes.

mod scratch;

use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction as Action, motor_panel::MotorAction,
    studio_shell::StudioId,
};
use std::{fs, path::PathBuf};

struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        Self(scratch::create_dir(
            std::env::temp_dir(),
            "analysis-journey",
        ))
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sim() -> App {
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    app
}

fn motor(app: &mut App, action: MotorAction) {
    app.execute_mode_ui_action(Action::Motor(action)).unwrap();
}

#[test]
fn motor_csv_never_claims_an_existing_staging_entry() {
    let files = Files::new();
    let mut app = sim();
    motor(&mut app, MotorAction::Toggle);
    motor(&mut app, MotorAction::Run);
    let panel = &app.workspace.interactive.motor;
    let expected = panel.scope_csv().unwrap();
    assert!(expected.starts_with("t_s,speed_rad_s\n"));
    let dest = files.0.join("result.csv");
    let staging = files
        .0
        .join(format!(".motor-csv-{}.tmp", std::process::id()));
    fs::write(&dest, b"previous export").unwrap();
    fs::write(&staging, b"unrelated notes").unwrap();
    let collision = panel.export_csv(&dest);
    assert_eq!(fs::read(&staging).unwrap(), b"unrelated notes");
    assert_eq!(fs::read(&dest).unwrap(), b"previous export");
    assert!(collision.is_err());
    fs::remove_file(&staging).unwrap();
    let blocked = files.0.join("directory");
    fs::create_dir(&blocked).unwrap();
    fs::write(blocked.join("important"), b"keep").unwrap();
    assert!(panel.export_csv(&blocked).is_err());
    assert_eq!(fs::read(blocked.join("important")).unwrap(), b"keep");
    assert!(!staging.exists());
    panel.export_csv(&dest).unwrap();
    assert_eq!(fs::read_to_string(dest).unwrap(), expected);
    assert!(!staging.exists());
}

#[test]
fn late_replacement_of_a_published_staging_name_survives_cleanup() {
    let files = Files::new();
    let destination = files.0.join("export.csv");
    let mut replaced = None;
    desktop_studio::path_requests::write_new_bytes_with_link(
        &destination,
        b"t_s,speed_rad_s\n0,0\n",
        false,
        |stage, target| {
            // After the complete payload reaches the target, a second writer
            // claims the old name before the publish helper can clean it up.
            fs::rename(stage, target)?;
            fs::write(stage, b"second writer")?;
            replaced = Some(stage.to_owned());
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(fs::read(destination).unwrap(), b"t_s,speed_rad_s\n0,0\n");
    assert_eq!(fs::read(replaced.unwrap()).unwrap(), b"second writer");
}
