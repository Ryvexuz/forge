//! Mode switching, lazy first-select activation, and atomic `apply_checked` tests (`d15`, `d16`, `d25`).

#[path = "support/test_core.rs"]
mod test_core;

use editor_shell::dock::{DockTree, PanelId, Rect};
use editor_shell::layout_file::Layout;
use editor_shell::mode::{ModeDescriptor, ModeRegistry, RegistryError, Workspace};
use editor_shell::panel::{PanelProvider, RegisteredProvider};
use editor_shell::protocol::{CoreEdit, CoreValue, DrawCmd, DrawList, PanelInputMsg, PanelOutputMsg};
use editor_shell::services::CoreAccess;
use editor_shell::theme::Theme;
use std::cell::Cell;
use std::rc::Rc;
use test_core::TestCore;

struct ModeAPanel;
impl PanelProvider for ModeAPanel {
    fn kind(&self) -> &str {
        "mode_a.editor"
    }
    fn on_input(&mut self, _panel_id: PanelId, _msg: &PanelInputMsg) -> Vec<PanelOutputMsg> {
        vec![PanelOutputMsg::ApplyEdits(vec![CoreEdit::SetProperty {
            object_id: 1,
            key: "prop_1".into(),
            value: CoreValue::Int(4242),
        }])]
    }
    fn draw(&mut self, _panel_id: PanelId, core: &dyn CoreAccess, _rect: Rect) -> Result<DrawList, String> {
        let props = core.properties_for(1);
        let label = format!("A:{}", props.len());
        Ok(DrawList {
            commands: vec![DrawCmd::Glyphs {
                x: 0,
                y: 0,
                rgba: 0xffff_ffff,
                cells: label.into_bytes(),
            }],
        })
    }
    fn state(&self, _panel_id: PanelId) -> Vec<u8> {
        vec![]
    }
    fn restore_state(&mut self, _panel_id: PanelId, _bytes: &[u8]) {}
}

struct ModeBPanel {
    observed_prop_1: i64,
}
impl PanelProvider for ModeBPanel {
    fn kind(&self) -> &str {
        "mode_b.inspector"
    }
    fn on_input(&mut self, _panel_id: PanelId, _msg: &PanelInputMsg) -> Vec<PanelOutputMsg> {
        vec![]
    }
    fn draw(&mut self, _panel_id: PanelId, core: &dyn CoreAccess, _rect: Rect) -> Result<DrawList, String> {
        let props = core.properties_for(1);
        if let Some(p) = props.iter().find(|p| p.key == "prop_1") {
            if let CoreValue::Int(v) = p.value {
                self.observed_prop_1 = v;
            }
        }
        Ok(DrawList {
            commands: vec![DrawCmd::Rect {
                x: 0,
                y: 0,
                w: 10,
                h: 10,
                rgba: 0x00ff_00ff,
            }],
        })
    }
    fn state(&self, _panel_id: PanelId) -> Vec<u8> {
        vec![]
    }
    fn restore_state(&mut self, _panel_id: PanelId, _bytes: &[u8]) {}
}

#[test]
fn mode_switch_shares_live_core() {
    let mut core = TestCore::new();
    let layout = Layout {
        active_mode: "mode_a".into(),
        perspectives: vec![
            ("mode_a".into(), DockTree::new_single("mode_a.editor", vec![]).unwrap()),
            ("mode_b".into(), DockTree::new_single("mode_b.inspector", vec![]).unwrap()),
        ],
    };
    let mut ws = Workspace::new(layout, Theme::default());
    ws.registry
        .register(
            "builtin.a",
            ModeDescriptor {
                id: "mode_a".into(),
                name: "Mode A".into(),
                group: "group.a".into(),
                panel_kinds: vec!["mode_a.editor".into()],
                tool_ids: vec!["a.edit".into()],
            },
            None,
        )
        .unwrap();
    ws.registry
        .register(
            "builtin.b",
            ModeDescriptor {
                id: "mode_b".into(),
                name: "Mode B".into(),
                group: "group.b".into(),
                panel_kinds: vec!["mode_b.inspector".into()],
                tool_ids: vec!["b.view".into()],
            },
            None,
        )
        .unwrap();
    ws.register_provider(RegisteredProvider::new("builtin.a", Box::new(ModeAPanel)));
    ws.register_provider(RegisteredProvider::new(
        "builtin.b",
        Box::new(ModeBPanel { observed_prop_1: -1 }),
    ));

    let rev0 = core.revision();
    let hash0 = core.content_hash();

    // Switch modes 100 times -> zero copy calls, unchanged core revision and content hash.
    for i in 0..100 {
        let target = if i % 2 == 0 { "mode_a" } else { "mode_b" };
        ws.switch_mode(target).unwrap();
    }
    assert_eq!(core.copy_call_count(), 0);
    assert_eq!(core.revision(), rev0);
    assert_eq!(core.content_hash(), hash0);

    // Edit through Mode A's panel, then read through Mode B's panel with no transfer call.
    ws.switch_mode("mode_a").unwrap();
    let outputs = ws
        .providers
        .get_mut("mode_a.editor")
        .unwrap()
        .safe_on_input(PanelId(1), &PanelInputMsg::Focus { focused: true })
        .unwrap();
    for out in outputs {
        if let PanelOutputMsg::ApplyEdits(edits) = out {
            core.apply_checked(&edits).unwrap();
        }
    }
    assert_eq!(core.revision(), rev0 + 1);

    ws.switch_mode("mode_b").unwrap();
    let rect = Rect {
        x: 0,
        y: 0,
        w: 200,
        h: 200,
    };
    ws.providers
        .get_mut("mode_b.inspector")
        .unwrap()
        .safe_draw(PanelId(1), &core, rect)
        .unwrap();
    assert_eq!(core.get_prop(1, "prop_1"), Some(&CoreValue::Int(4242)));
    assert_eq!(core.copy_call_count(), 0);
}

#[test]
fn mode_activates_group_on_first_select() {
    let mut reg = ModeRegistry::new();
    let c1 = Rc::new(Cell::new(0u32));
    let c2 = Rc::new(Cell::new(0u32));
    let c3 = Rc::new(Cell::new(0u32));

    let c1_cl = Rc::clone(&c1);
    reg.register(
        "g1",
        ModeDescriptor {
            id: "m1".into(),
            name: "M1".into(),
            group: "group.1".into(),
            panel_kinds: vec!["m1.p".into()],
            tool_ids: vec!["m1.t".into()],
        },
        Some(Box::new(move || c1_cl.set(c1_cl.get() + 1))),
    )
    .unwrap();

    let c2_cl = Rc::clone(&c2);
    reg.register(
        "g2",
        ModeDescriptor {
            id: "m2".into(),
            name: "M2".into(),
            group: "group.2".into(),
            panel_kinds: vec!["m2.p".into()],
            tool_ids: vec!["m2.t".into()],
        },
        Some(Box::new(move || c2_cl.set(c2_cl.get() + 1))),
    )
    .unwrap();

    let c3_cl = Rc::clone(&c3);
    reg.register(
        "g3",
        ModeDescriptor {
            id: "m3".into(),
            name: "M3".into(),
            group: "group.3".into(),
            panel_kinds: vec!["m3.p".into()],
            tool_ids: vec!["m3.t".into()],
        },
        Some(Box::new(move || c3_cl.set(c3_cl.get() + 1))),
    )
    .unwrap();

    // Registering activates none.
    assert_eq!((c1.get(), c2.get(), c3.get()), (0, 0, 0));
    assert_eq!(reg.activation_count("m1"), 0);

    // Selecting m1 activates it once; selecting again does not re-activate.
    reg.select("m1").unwrap();
    assert_eq!((c1.get(), c2.get(), c3.get()), (1, 0, 0));
    assert_eq!(reg.activation_count("m1"), 1);

    reg.select("m1").unwrap();
    assert_eq!((c1.get(), c2.get(), c3.get()), (1, 0, 0));
    assert_eq!(reg.activation_count("m1"), 1);

    // Duplicate panel kind from another owner fails with IdOwned.
    let hijack = reg.register(
        "evil",
        ModeDescriptor {
            id: "m_evil".into(),
            name: "Evil".into(),
            group: "group.evil".into(),
            panel_kinds: vec!["m1.p".into()],
            tool_ids: vec![],
        },
        None,
    );
    assert!(matches!(hijack, Err(RegistryError::IdOwned { .. })));
}

fn lcg(s: u64) -> u64 {
    s.wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407)
}

#[test]
fn apply_checked_is_atomic() {
    let mut core = TestCore::new();
    let mut rng = 0xdead_beef_cafe_1234u64;

    for case_idx in 0..1000 {
        rng = lcg(rng);
        let batch_len = 2 + ((rng as usize) % 15);
        rng = lcg(rng);
        let bad_pos = (rng as usize) % batch_len;

        let mut edits = Vec::with_capacity(batch_len);
        for pos in 0..batch_len {
            if pos == bad_pos {
                let bad_edit = match (case_idx + pos) % 5 {
                    0 => CoreEdit::SetProperty {
                        object_id: 999_999,
                        key: "prop_1".into(),
                        value: CoreValue::Int(1),
                    },
                    1 => CoreEdit::SetProperty {
                        object_id: 1,
                        key: "prop_0".into(),
                        value: CoreValue::Float(f64::NAN),
                    },
                    2 => CoreEdit::SetProperty {
                        object_id: 1,
                        key: "prop_1".into(),
                        value: CoreValue::Bool(false),
                    },
                    3 => CoreEdit::SetProperty {
                        object_id: 1,
                        key: "readonly_tag".into(),
                        value: CoreValue::Int(9),
                    },
                    _ => CoreEdit::SelectObject { object_id: 500_000 },
                };
                edits.push(bad_edit);
            } else {
                edits.push(CoreEdit::SetProperty {
                    object_id: 1,
                    key: "prop_1".into(),
                    value: CoreValue::Int((case_idx as i64) * 100 + pos as i64),
                });
            }
        }

        let rev_before = core.revision();
        let hash_before = core.content_hash();
        let err = core.apply_checked(&edits).unwrap_err();
        assert_eq!(err.edit_index(), Some(bad_pos));
        assert_eq!(core.revision(), rev_before);
        assert_eq!(core.content_hash(), hash_before);
        core.validate().unwrap();
    }
}
