use desktop_studio::{
    DesktopStudioApp as App, modes_ui::ModeUiAction as Ui, motor_panel::MotorAction,
    sim_notebook::Action as A, studio_shell::StudioId, win32_host::HostEvent as E,
};
use std::{fs, process::Command, time::SystemTime};

#[test]
fn requires_explicit_local_file_and_rejects_unbounded_or_invalid_work() {
    let cli = env!("CARGO_BIN_EXE_broadsword-studio");
    let help = Command::new(cli).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--notebook")
    );
    for args in [
        vec!["--notebook"],
        vec!["--notebook", "--play"],
        vec!["--notebook", "x.book", "--play"],
    ] {
        let invalid = Command::new(cli).args(args).output().unwrap();
        assert_eq!(invalid.status.code(), Some(1));
        assert!(
            String::from_utf8(invalid.stderr)
                .unwrap()
                .contains("--notebook")
        );
    }
    let dir = foundation::native::resolve_scratch_dir(None).join(format!(
        "guard-{}",
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    let good = dir.join("sample.book");
    let source = "schema=matrix-notebook-v1\r\n%% first\r\nx=12\r\n%% second\r\ny=2*x\r\n%% third\r\nz=y+1\r\n";
    fs::write(&good, source).unwrap();
    let bad = dir.join("bad.book");
    let mut app = App::new_cpu_preview();
    app.select_studio(StudioId::Cad);
    assert!(app.open_notebook(&good).is_err());
    app.select_studio(StudioId::SimAnalysis);
    assert!(app.click_mode_ui(170, 205).unwrap());
    assert!(app.mode_status.contains("--notebook"));
    app.execute_mode_ui_action(Ui::Motor(MotorAction::Toggle))
        .unwrap();
    assert!(app.open_notebook(&good).is_err());
    app.execute_mode_ui_action(Ui::Motor(MotorAction::Toggle))
        .unwrap();
    app.open_notebook(&good).unwrap();
    assert!(
        app.execute_mode_ui_action(Ui::Motor(MotorAction::Toggle))
            .is_err()
    );
    assert!(app.open_notebook(&dir).is_err());
    assert!(app.open_notebook(&dir.join("missing.book")).is_err());
    let wrong = dir.join("wrong.txt");
    fs::write(&wrong, source).unwrap();
    assert!(app.open_notebook(&wrong).is_err());
    for (body, reason) in [
        ("x=1/0".to_owned(), "invalid matrix"),
        ("x=missing(1)".into(), "unknown symbol"),
        ("x=eye(99999999)".into(), "max_elements"),
        ("x=zeros(1,10000); y=conv(x,x)".into(), "work limit"),
        ("x=1\n%% another\nx=2".into(), "only once"),
        ("x=1\n%% a plot=q\ny=3".into(), "unknown plot"),
        ("x=1\n%% a\ny=1\n%% a\nz=3".into(), "duplicate"),
        ("x=1".to_string() + &" ".repeat(78), "80 printable"),
        ("x=1\n".to_string() + &"#\n".repeat(9), "9 lines"),
        ("x=1".to_string() + &" ".repeat(16384), "16 KiB"),
        (
            format!("x={}1{}", "(".repeat(25), ")".repeat(25)),
            "nesting",
        ),
    ] {
        fs::write(
            &bad,
            format!("schema=matrix-notebook-v1\n%% test\n{body}\n"),
        )
        .unwrap();
        let err = app.open_notebook(&bad).unwrap_err();
        assert!(err.contains(reason), "{err} expected {reason}");
        assert_eq!(
            app.notebook_output().unwrap().value("z").unwrap().data,
            [25.]
        );
    }
    let invalid = Command::new(cli)
        .arg("--notebook")
        .arg(&bad)
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        String::from_utf8(invalid.stderr)
            .unwrap()
            .contains("nesting")
    );
    assert!(app.click_mode_ui(620, 86).unwrap());
    app.step_and_render().unwrap();
    for ev in [
        E::TextEnd,
        E::TextEnter,
        E::TextChar('q'),
        E::TextChar('='),
        E::TextChar('z'),
        E::TextChar('*'),
        E::TextChar('2'),
        E::RunPreset,
    ] {
        app.handle_event(ev).unwrap();
    }
    assert_eq!(
        app.notebook_output().unwrap().value("q").unwrap().data,
        [50.]
    );
    app.execute_mode_ui_action(Ui::Notebook(A::Previous))
        .unwrap();
    app.handle_event(E::TextEnd).unwrap();
    app.handle_event(E::TextChar('0')).unwrap();
    app.handle_event(E::RunPreset).unwrap();
    assert_eq!(
        app.notebook_output().unwrap().value("q").unwrap().data,
        [482.]
    );
    app.handle_event(E::Undo).unwrap();
    assert_eq!(
        app.notebook_output().unwrap().value("q").unwrap().data,
        [50.]
    );
    app.handle_event(E::Redo).unwrap();
    assert_eq!(
        app.notebook_output().unwrap().value("q").unwrap().data,
        [482.]
    );
    app.handle_event(E::TextChar('é')).unwrap();
    assert!(app.mode_status.contains("ASCII"));
    assert_eq!(
        app.notebook_output().unwrap().value("q").unwrap().data,
        [482.]
    );
    for _ in 0..76 {
        app.handle_event(E::TextChar(' ')).unwrap();
    }
    assert!(app.mode_status.contains("80 characters"));
    app.handle_event(E::RunPreset).unwrap();
    assert_eq!(
        app.notebook_output().unwrap().value("q").unwrap().data,
        [482.]
    );
    assert_eq!(fs::read_to_string(good).unwrap(), source);
}
