//! Panel protocol binary encoding round-trip and negative rejection tests (`d17`).

use editor_shell::protocol::{
    decode, encode, CoreEdit, CoreValue, DrawCmd, DrawList, HostCallKind, PanelInputMsg,
    PanelOutputMsg, ProtocolError, ProtocolMsg, Registration, MAX_STRING_BYTES,
};

#[test]
fn panel_protocol_round_trip() {
    let msgs = vec![
        ProtocolMsg::Input(PanelInputMsg::MouseMove { x: -12, y: 400 }),
        ProtocolMsg::Input(PanelInputMsg::MouseButton {
            button: 1,
            down: true,
            x: 50,
            y: 60,
        }),
        ProtocolMsg::Input(PanelInputMsg::Wheel {
            delta_x: -5,
            delta_y: 120,
            x: 10,
            y: 20,
        }),
        ProtocolMsg::Input(PanelInputMsg::Key {
            code: 65,
            down: false,
            modifiers: 3,
        }),
        ProtocolMsg::Input(PanelInputMsg::Focus { focused: true }),
        ProtocolMsg::Input(PanelInputMsg::Resize { w: 1920, h: 1080 }),
        ProtocolMsg::Input(PanelInputMsg::RestoreState {
            bytes: vec![1, 2, 3, 255],
        }),
        ProtocolMsg::Output(PanelOutputMsg::Draw(DrawList {
            commands: vec![
                DrawCmd::ClipPush {
                    x: 0,
                    y: 0,
                    w: 100,
                    h: 100,
                },
                DrawCmd::Rect {
                    x: 1,
                    y: 2,
                    w: 30,
                    h: 40,
                    rgba: 0x1122_33ff,
                },
                DrawCmd::Line {
                    x0: 0,
                    y0: 0,
                    x1: 99,
                    y1: 99,
                    rgba: 0xff00_00ff,
                },
                DrawCmd::Glyphs {
                    x: 5,
                    y: 6,
                    rgba: 0xffff_ffff,
                    cells: b"hello".to_vec(),
                },
                DrawCmd::Image {
                    x: 10,
                    y: 10,
                    w: 2,
                    h: 2,
                    rgba_bytes: vec![0xff; 16],
                },
                DrawCmd::ClipPop,
            ],
        })),
        ProtocolMsg::Output(PanelOutputMsg::State(vec![])),
        ProtocolMsg::Output(PanelOutputMsg::FocusPanel(42)),
        ProtocolMsg::Output(PanelOutputMsg::SelectCoreId(99)),
        ProtocolMsg::Output(PanelOutputMsg::ApplyEdits(vec![
            CoreEdit::SelectObject { object_id: 7 },
            CoreEdit::SetProperty {
                object_id: 7,
                key: "gain".into(),
                value: CoreValue::Float(1.5),
            },
            CoreEdit::SetProperty {
                object_id: 7,
                key: "flag".into(),
                value: CoreValue::Bool(true),
            },
            CoreEdit::SetProperty {
                object_id: 7,
                key: "count".into(),
                value: CoreValue::Int(-42),
            },
            CoreEdit::SetProperty {
                object_id: 7,
                key: "label".into(),
                value: CoreValue::Text("mesh".into()),
            },
            CoreEdit::SetProperty {
                object_id: 7,
                key: "ref".into(),
                value: CoreValue::Id(123),
            },
        ])),
        ProtocolMsg::Output(PanelOutputMsg::Error("named failure".into())),
        ProtocolMsg::Register(Registration {
            mode_id: "vendor.plug.mode".into(),
            mode_name: "Vendor Mode".into(),
            group: "vendor.plug".into(),
            panel_kinds: vec!["vendor.plug.p1".into(), "vendor.plug.p2".into()],
            tool_ids: vec!["vendor.plug.t1".into()],
        }),
        ProtocolMsg::HostCall {
            kind: HostCallKind::Draw,
            panel_id: 5,
            x: 10,
            y: 20,
            w: 300,
            h: 200,
            payload: vec![7, 8, 9],
        },
    ];

    for msg in msgs {
        let bytes = encode(&msg).expect("encode");
        let decoded = decode(&bytes).expect("decode");
        assert_eq!(decoded, msg);
    }
}

#[test]
fn panel_protocol_rejects_bad_bytes() {
    let sample = ProtocolMsg::Register(Registration {
        mode_id: "m".into(),
        mode_name: "Mode".into(),
        group: "g".into(),
        panel_kinds: vec!["m.p".into()],
        tool_ids: vec!["m.t".into()],
    });
    let valid = encode(&sample).unwrap();

    // Truncated at every byte offset
    for cut in 0..valid.len() {
        assert!(
            matches!(decode(&valid[..cut]), Err(ProtocolError::Truncated)),
            "expected Truncated at offset {cut}"
        );
    }

    // Trailing byte
    let mut with_trailing = valid.clone();
    with_trailing.push(0);
    assert!(matches!(
        decode(&with_trailing),
        Err(ProtocolError::TrailingBytes(1))
    ));

    // Wrong version
    let mut bad_ver = valid.clone();
    bad_ver[0] = 9;
    assert!(matches!(
        decode(&bad_ver),
        Err(ProtocolError::UnsupportedVersion(9))
    ));

    // Unknown tag
    let mut bad_tag = valid.clone();
    bad_tag[1] = 200;
    assert!(matches!(decode(&bad_tag), Err(ProtocolError::UnknownTag(200))));

    // Oversized string length
    let too_long = "x".repeat(MAX_STRING_BYTES + 1);
    assert!(matches!(
        encode(&ProtocolMsg::Output(PanelOutputMsg::Error(too_long))),
        Err(ProtocolError::LengthExceedsLimit { .. })
    ));

    // Invalid UTF-8 in Register mode_id
    let mut bad_utf8 = vec![1u8, 3u8, 6u8, 0, 0, 0, 2, 0, 0, 0, 0xff, 0xfe];
    let _ = &mut bad_utf8;
    assert!(matches!(decode(&bad_utf8), Err(ProtocolError::InvalidUtf8)));
}
