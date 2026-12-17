//! Out-of-process `good` plugin end-to-end test, unified registration path, and in-process `catch_unwind` containment (`d22`, `d23`).

#[path = "support/plugin_build.rs"]
mod plugin_build;
#[path = "support/test_core.rs"]
mod test_core;

use editor_shell::atlas;
use editor_shell::dock::{DockTree, PanelId, RATIO_SCALE, Rect, SplitDir};
use editor_shell::frame::{FakeClock, run_frame};
use editor_shell::layout_file::Layout;
use editor_shell::mode::{ModeRegistry, Workspace};
use editor_shell::paint::Framebuffer;
use editor_shell::panel::{PanelProvider, RegisteredProvider};
use editor_shell::plugin::{PluginHost, PluginOutcome};
use editor_shell::protocol::{
    CoreValue, DrawCmd, DrawList, HostCallKind, PanelInputMsg, PanelOutputMsg, ProtocolMsg,
    Registration,
};
use editor_shell::services::CoreAccess;
use editor_shell::theme::Theme;
use std::path::{Path, PathBuf};
use test_core::TestCore;

#[test]
fn good_plugin_registers_mode_panel_tool() {
    let host_exe = Path::new(env!("CARGO_BIN_EXE_plugin_host"));
    let plugin_lib = plugin_build::ensure_example_plugin("good", Some(host_exe));

    let mut host =
        PluginHost::spawn("good", host_exe, plugin_lib.path(), 2_000).expect("spawn plugin_host");
    assert_eq!(host.outcome, PluginOutcome::Ok);

    let mut registry = ModeRegistry::new();
    host.register_into(&mut registry)
        .expect("register good plugin");
    let desc = registry
        .descriptor("test.good.mode")
        .expect("mode registered");
    assert_eq!(desc.panel_kinds, vec!["test.good.panel".to_string()]);
    assert_eq!(desc.tool_ids, vec!["test.good.tool".to_string()]);

    // Select once -> activates once; select again -> still 1
    assert_eq!(registry.activation_count("test.good.mode"), 0);
    registry.select("test.good.mode").unwrap();
    assert_eq!(registry.activation_count("test.good.mode"), 1);
    registry.select("test.good.mode").unwrap();
    assert_eq!(registry.activation_count("test.good.mode"), 1);

    let mut core = TestCore::new();
    let dl = host
        .draw_panel(
            PanelId(1),
            Rect {
                x: 0,
                y: 0,
                w: 300,
                h: 200,
            },
            &mut core,
        )
        .expect("draw from good plugin");
    assert!(
        !dl.commands.is_empty(),
        "good plugin returned empty draw list"
    );

    // Trigger its single valid edit through Input -> apply_checked raises revision by exactly 1
    let rev_before = core.revision();
    let payload = editor_shell::protocol::encode(&ProtocolMsg::Input(PanelInputMsg::MouseButton {
        button: 0,
        down: true,
        x: 10,
        y: 10,
    }))
    .unwrap();
    let _reply = host
        .call_with_core(
            &ProtocolMsg::HostCall {
                kind: HostCallKind::Input,
                panel_id: 1,
                x: 0,
                y: 0,
                w: 300,
                h: 200,
                payload,
            },
            &mut core,
        )
        .expect("good plugin input call");

    assert_eq!(host.applied_edits, 1);
    assert_eq!(host.rejected_edits.len(), 0);
    assert_eq!(core.revision(), rev_before + 1);
    assert_eq!(core.get_prop(1, "prop_1"), Some(&CoreValue::Int(777)));
    core.validate().unwrap();
}

struct PanickingPanel;
impl PanelProvider for PanickingPanel {
    fn kind(&self) -> &str {
        "builtin.panic_panel"
    }
    fn on_input(&mut self, _panel_id: PanelId, _msg: &PanelInputMsg) -> Vec<PanelOutputMsg> {
        vec![]
    }
    fn draw(
        &mut self,
        _panel_id: PanelId,
        _core: &dyn CoreAccess,
        _rect: Rect,
    ) -> Result<DrawList, String> {
        panic!("simulated in-process panel panic");
    }
    fn state(&self, _panel_id: PanelId) -> Vec<u8> {
        vec![]
    }
    fn restore_state(&mut self, _panel_id: PanelId, _bytes: &[u8]) {}
}

struct HealthyPanel;
impl PanelProvider for HealthyPanel {
    fn kind(&self) -> &str {
        "builtin.healthy_panel"
    }
    fn on_input(&mut self, _panel_id: PanelId, _msg: &PanelInputMsg) -> Vec<PanelOutputMsg> {
        vec![]
    }
    fn draw(
        &mut self,
        _panel_id: PanelId,
        _core: &dyn CoreAccess,
        rect: Rect,
    ) -> Result<DrawList, String> {
        Ok(DrawList {
            commands: vec![DrawCmd::Rect {
                x: rect.x + 2,
                y: rect.y + 2,
                w: (rect.w - 4).max(2),
                h: (rect.h - 4).max(2),
                rgba: 0x33aa_55ff,
            }],
        })
    }
    fn state(&self, _panel_id: PanelId) -> Vec<u8> {
        vec![]
    }
    fn restore_state(&mut self, _panel_id: PanelId, _bytes: &[u8]) {}
}

#[test]
fn in_process_panic_contained_core_valid() {
    let mut tree = DockTree::new_single("builtin.panic_panel", vec![]).unwrap();
    tree.split(
        PanelId(1),
        SplitDir::Horizontal,
        RATIO_SCALE / 2,
        "builtin.healthy_panel",
        vec![],
    )
    .unwrap();
    let layout = Layout {
        active_mode: "builtin".into(),
        perspectives: vec![("builtin".into(), tree)],
    };
    let mut ws = Workspace::new(layout, Theme::default());
    ws.register_provider(RegisteredProvider::new(
        "builtin.group",
        Box::new(PanickingPanel),
    ));
    ws.register_provider(RegisteredProvider::new(
        "builtin.group",
        Box::new(HealthyPanel),
    ));

    let atlas_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("atlas_box_8x16_v1.pgm");
    let atlas = atlas::load(&std::fs::read(atlas_path).unwrap()).unwrap();
    let mut core = TestCore::new();
    let rev0 = core.revision();
    let mut fb = Framebuffer::new(640, 480);
    let clock = FakeClock::new(0);

    let rep = run_frame(&mut ws, &mut core, &atlas, &mut fb, &clock, &[]).unwrap();
    assert_eq!(rep.failed_panels, 1);
    assert_eq!(rep.panels_painted, 1);

    let panicking_entry = ws.providers.get("builtin.panic_panel").unwrap();
    assert!(panicking_entry.is_disabled());
    let reason = panicking_entry.disabled_reason.as_deref().unwrap();
    assert!(
        reason.contains("simulated in-process panel panic"),
        "unexpected panic reason: {reason}"
    );
    assert_eq!(core.revision(), rev0);
    core.validate().unwrap();
}

#[test]
fn builtin_and_plugin_share_registration_path() {
    let host_exe = Path::new(env!("CARGO_BIN_EXE_plugin_host"));
    let plugin_lib = plugin_build::ensure_example_plugin("good", Some(host_exe));
    let mut host =
        PluginHost::spawn("good", host_exe, plugin_lib.path(), 2_000).expect("spawn plugin_host");

    let mut registry = ModeRegistry::new();
    let builtin_msg = ProtocolMsg::Register(Registration {
        mode_id: "builtin.model".into(),
        mode_name: "Model".into(),
        group: "group.model".into(),
        panel_kinds: vec!["builtin.model.viewport".into()],
        tool_ids: vec!["builtin.model.select".into()],
    });
    registry
        .register_via_message("builtin.model", &builtin_msg, None)
        .unwrap();
    host.register_into(&mut registry).unwrap();

    assert!(registry.descriptor("builtin.model").is_some());
    assert!(registry.descriptor("test.good.mode").is_some());
    assert_eq!(
        registry.panel_owner("builtin.model.viewport"),
        Some("builtin.model")
    );
    assert_eq!(registry.panel_owner("test.good.panel"), Some("good"));
}
