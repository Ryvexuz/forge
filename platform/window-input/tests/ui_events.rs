//! The log format for the events interfaces need, next to the older ones.

use window_input::events::{
    EventKind, InputEvent, KeyModifiers, MouseButton, WindowId, decode_log, encode_log,
};

fn event(kind: EventKind) -> InputEvent {
    InputEvent {
        window: WindowId(3),
        t0_us: 10,
        t1_us: 12,
        kind,
    }
}

#[test]
fn every_new_event_survives_the_log() {
    let events: Vec<_> = [
        EventKind::Modifiers(KeyModifiers {
            shift: true,
            alt: true,
            ..Default::default()
        }),
        EventKind::Text("a,b\\c\nd\r\n日本 🚀".to_string()),
        EventKind::Text(String::new()),
        EventKind::Composition {
            text: "にほん,".to_string(),
            selection: Some((1, 2)),
        },
        EventKind::Composition {
            text: String::new(),
            selection: None,
        },
        EventKind::Wheel { x: -0.1, y: 1.0e-7 },
        EventKind::Pinch { scale: 1.0625 },
        EventKind::Focus { gained: true },
        EventKind::Scale { factor: 1.5 },
        EventKind::PointerLeft,
        EventKind::MouseMotion { dx: -3.5, dy: 12.0 },
        EventKind::ExtraButton {
            button: 5,
            down: true,
            x: -4,
            y: 7,
        },
        EventKind::FileHover { x: 1, y: 2 },
        EventKind::FileDrop {
            path: "C:\\new, files\\räder.exr".to_string(),
            x: 1,
            y: 2,
        },
        EventKind::FileLeave,
        EventKind::MouseButton {
            button: MouseButton::Left,
            down: true,
            x: 1,
            y: 2,
        },
    ]
    .into_iter()
    .map(event)
    .collect();
    let log = encode_log(&events);
    assert_eq!(log.lines().count(), events.len() + 1, "one line per event");
    assert_eq!(decode_log(&log).unwrap(), events);
}

#[test]
fn a_log_reads_well() {
    let log = encode_log(&[
        event(EventKind::Text("Size, m".to_string())),
        event(EventKind::Wheel { x: 0.0, y: -1.5 }),
        event(EventKind::Focus { gained: false }),
    ]);
    assert_eq!(
        log,
        "wininput 1\n\
         log,3,10,12,text,Size\\c m\n\
         log,3,10,12,wheel,0,-1.5\n\
         log,3,10,12,focus,0\n"
    );
}

#[test]
fn damaged_lines_are_refused() {
    for line in [
        "text",
        "text,a,b",
        "text,a\\x",
        "text,a\\",
        "mods,16",
        "mods,-1",
        "wheel,NaN,0",
        "wheel,inf,0",
        "wheel,1",
        "pinch,0",
        "pinch,-1",
        "scale,0",
        "focus,2",
        "compose,1,,a",
        "leave,1",
        "motion,1",
        "motion,NaN,0",
        "xbtn,4,1,2",
        "fdrop,1,2",
        "nonsense",
    ] {
        let log = format!("wininput 1\nlog,1,0,0,{line}\n");
        assert!(decode_log(&log).is_err(), "{line:?} was accepted");
    }
}
