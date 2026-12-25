use agent_api::PermissionScope::{Compute, ReadOnly, SceneMutate};
use asset_db::{AssetKind, sha256_hex};
use desktop_studio::{
    DesktopStudioApp,
    model_agent::{ModelAction, ModelAgent, ModelAgentError as Fault, ModelReceipt, ModelRequest},
    studio_shell::StudioId,
};
use std::sync::atomic::AtomicBool;

const CREATE: &str = r#"{"version":1,"request_id":"new","action":"create"}"#;
const QUERY: &str = r#"{"version":1,"request_id":"read","action":"query"}"#;
static RUN: AtomicBool = AtomicBool::new(false);

fn capture(app: &mut DesktopStudioApp, label: &str) -> (String, String) {
    let path =
        std::env::temp_dir().join(format!("model-agent-{}-{label}.model", std::process::id()));
    app.run_script_text(&format!("model_save {}", path.display()))
        .unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"schema=model_scene_v1\n"));
    let sha = sha256_hex(&bytes);
    println!("model {label} path={} sha256={sha}", path.display());
    (path.to_str().unwrap().to_owned(), sha)
}

fn query(app: &mut DesktopStudioApp) -> ModelReceipt {
    let r = ModelAgent::new(ReadOnly, 1)
        .execute_json(app, QUERY, &RUN)
        .unwrap();
    assert_eq!(r.action, "query");
    assert_eq!(r.prior_sha256.as_ref(), Some(&r.sha256));
    r
}

#[test]
fn panel_clicks_save_and_reopen_match_agent_history() {
    let mut app = DesktopStudioApp::new();
    let mut agent = ModelAgent::new(SceneMutate, 4);
    let first = agent.execute_json(&mut app, CREATE, &RUN).unwrap();
    assert_eq!((first.triangles, first.undo, first.redo), (36, 0, 0));
    assert_eq!(first.prior_sha256, None);
    let mut receipts = vec![first];
    for (op, arg, expected) in [
        ("subdivide", r#","levels":1"#, (216, 1, 0)),
        ("undo", "", (36, 0, 1)),
        ("redo", "", (216, 1, 0)),
    ] {
        let previous = &receipts.last().unwrap().sha256;
        let line = format!(
            r#"{{"version":1,"request_id":"do-{op}","action":"{op}"{arg},"expected_sha256":"{previous}"}}"#
        );
        let r = agent.execute_json(&mut app, &line, &RUN).unwrap();
        assert_eq!(r.request_id, format!("do-{op}"));
        assert_eq!(r.action, op);
        assert_eq!(r.prior_sha256.as_ref(), Some(previous));
        assert_eq!((r.triangles, r.undo, r.redo), expected);
        assert_eq!(app.dag().source_tri_count, r.triangles);
        receipts.push(r);
    }
    assert_ne!(receipts[0].sha256, receipts[2].sha256); // redo survives undo
    assert_eq!(receipts[1].sha256, receipts[3].sha256);
    let (saved, sha) = capture(&mut app, "agent");
    assert_eq!(sha, receipts[3].sha256);
    drop(app);

    let mut panel = DesktopStudioApp::new();
    for ((x, y), r) in [(60, 160), (206, 160), (60, 192), (206, 192)]
        .into_iter()
        .zip(&receipts)
    {
        assert!(panel.click_mode_ui(x, y).unwrap());
        let state = query(&mut panel);
        assert_eq!(state.sha256, r.sha256);
        assert_eq!(
            (state.triangles, state.undo, state.redo),
            (r.triangles, r.undo, r.redo)
        );
    }
    let (_, clicked) = capture(&mut panel, "clicks");
    assert_eq!(clicked, sha);
    panel
        .run_script_text(&format!("model_open {saved}"))
        .unwrap();
    assert_eq!(query(&mut panel).sha256, sha);
    assert!(panel.click_mode_ui(60, 192).unwrap());
    assert_eq!(query(&mut panel).sha256, receipts[2].sha256);
}

#[test]
fn authority_cancellation_bad_revisions_and_wrong_view_preserve_the_live_model() {
    let mut app = DesktopStudioApp::new();
    let mut agent = ModelAgent::new(SceneMutate, 128);
    let first = agent.execute_json(&mut app, CREATE, &RUN).unwrap();
    let req = |op, sha: &str| ModelRequest {
        request_id: "edit".into(),
        action: op,
        expected_sha256: Some(sha.to_owned()),
    };
    let width = agent
        .execute(
            &mut app,
            req(ModelAction::SetWidth(7.5), &first.sha256),
            &RUN,
        )
        .unwrap();
    let floors = agent
        .execute(
            &mut app,
            req(ModelAction::SetFloors(5), &width.sha256),
            &RUN,
        )
        .unwrap();
    assert_eq!(floors.triangles, 60);
    let (path, sha) = capture(&mut app, "edited");
    let data = std::fs::read_to_string(path).unwrap();
    assert!(data.contains("width 7.5\nfloors 5\n"));
    assert_eq!(sha, floors.sha256);
    app.workspace.context.doc.db.upsert(
        "textures/protected",
        AssetKind::Texture,
        vec![2, 3, 5, 7],
        Default::default(),
    );
    let db = &app.workspace.context.doc.db;
    let seed = db.get_by_uri("textures/protected").unwrap().clone();
    let count = db.asset_count();
    let before = query(&mut app);
    let edit = req(ModelAction::Undo, &sha);
    for scope in [ReadOnly, Compute] {
        let mut ro = ModelAgent::new(scope, 1);
        assert_eq!(ro.execute(&mut app, edit.clone(), &RUN), Err(Fault::Denied));
    }
    let mut limited = ModelAgent::new(SceneMutate, 1);
    assert_eq!(
        limited.execute(&mut app, edit.clone(), &AtomicBool::new(true)),
        Err(Fault::Cancelled)
    );
    assert_eq!(limited.execute_json(&mut app, QUERY, &RUN).unwrap(), before);
    assert_eq!(
        limited.execute(&mut app, edit.clone(), &RUN),
        Err(Fault::BudgetExceeded)
    );
    assert_eq!(
        agent.execute(&mut app, req(ModelAction::Undo, &first.sha256), &RUN),
        Err(Fault::Stale)
    );
    assert!(agent.execute_json(&mut app, CREATE, &RUN).is_err());
    for op in [
        ModelAction::SetWidth(f64::NAN),
        ModelAction::SetWidth(1e90),
        ModelAction::SetFloors(0),
        ModelAction::SetFloors(1000),
        ModelAction::Subdivide(8),
        ModelAction::Redo,
    ] {
        assert!(
            agent.execute(&mut app, req(op, &sha), &RUN).is_err(),
            "{op:?}"
        );
        assert_eq!(query(&mut app), before);
    }
    app.select_studio(StudioId::ImageTexture);
    assert!(matches!(
        agent.execute(&mut app, edit.clone(), &RUN),
        Err(Fault::Editor(_))
    ));
    assert_eq!(app.active_studio, StudioId::ImageTexture);
    app.select_studio(StudioId::Dcc);
    assert_eq!(query(&mut app), before);
    let db = &app.workspace.context.doc.db;
    assert_eq!(db.asset_count(), count);
    assert_eq!(db.get_by_uri("textures/protected"), Some(&seed));
    let after = agent.execute(&mut app, edit, &RUN).unwrap();
    assert_eq!((after.triangles, after.undo, after.redo), (36, 1, 1));
}

#[test]
fn malformed_request_cannot_supply_scope_or_script() {
    for bad in [
        CREATE.replace("1,", "2,"),
        CREATE.replace("new", " "),
        CREATE.replace("new", &"x".repeat(65)),
        CREATE.replace("new", r#"a\nmodel_save"#),
        CREATE.replace("create", "model_open"),
        CREATE.replace("create", "undo"),
        CREATE.replace("create", "set_width"),
        CREATE.replace("create", "subdivide"),
        CREATE.replace("1,", r#"1,"expected_sha256":null,"#),
        CREATE.replace("create", "create\nmodel_save"),
        CREATE.replace("1,", r#"1,"scope":"scene_mutate","#),
        CREATE.replace("1,", r#"1,"action":"query","#),
        CREATE.replace("1,", r#"1,"path":"deny","#),
        format!("{}{}", CREATE, " ".repeat(1024)),
        format!(
            r#"{{"version":1,"request_id":"floors","action":"set_floors","floors":2.0,"expected_sha256":"{}"}}"#,
            "a".repeat(64)
        ),
    ] {
        assert!(ModelRequest::from_json(&bad).is_err(), "{bad}");
    }
}
