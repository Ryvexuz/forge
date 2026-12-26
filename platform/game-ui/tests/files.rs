//! Screens in files, and what the editor sees of them.

use game_ui::{
    FileUse, Fill, Kind, LookDef, Options, Part, PartDef, Prop, ScreenDef, Size, State, Ui, Value,
    Values,
};

const MENU: &str = r##"{
  "format": "game-screen",
  "version": 1,
  "layer": 3,
  "modal": true,
  "looks": {
    "choice": { "width": 300, "text_size": 32, "hover": { "scale": 1.05, "color": "#fc0" } }
  },
  "root": {
    "kind": "column", "align": "center", "background": "#000a",
    "children": [
      { "kind": "label", "name": "title", "text": "Paused", "text_size": 60 },
      { "kind": "label", "text": ["Coins ", { "text": "12", "color": "#fc0", "font": "fat.ttf" }] },
      { "kind": "button", "name": "resume", "look": "choice", "width": 340, "hover": { "scale": 1.1 },
        "children": [{ "kind": "label", "text": "Go On" }] },
      { "kind": "image", "picture": "../art/logo.png", "slices": [4, 4, 4, 4] },
      { "kind": "slider", "name": "volume", "value": 0.5, "step": 0.1 }
    ]
  }
}"##;

fn menu() -> ScreenDef {
    ScreenDef::from_json(MENU).unwrap()
}

fn wrong(from: &str, to: &str) -> String {
    let text = MENU.replacen(from, to, 1);
    assert_ne!(text, MENU, "`{from}` is not in it");
    ScreenDef::from_json(&text).unwrap_err()
}

#[test]
fn a_file_becomes_a_screen_and_the_same_file_again() {
    let menu = menu();
    assert_eq!((menu.layer, menu.modal), (3, true));
    let node = menu.node().unwrap();
    assert_eq!(node.children.len(), 5);
    let resume = &node.children[2];
    assert_eq!(resume.key.as_deref(), Some("resume"));
    // What it says itself wins over its look, and the rest of the look stays.
    let mut widths = resume.props.iter().filter(|p| matches!(p, Prop::Width(_)));
    assert_eq!(widths.next_back(), Some(&Prop::Width(Size::Units(340.0))));
    assert!(resume.props.contains(&Prop::TextSize(32.0)));
    let mut hover = resume.states.iter().filter(|(s, _)| *s == State::Hover);
    let (_, hover) = hover.next_back().unwrap();
    assert!(hover.contains(&Prop::Scale(1.1)));
    assert!(hover.contains(&Prop::Color([1.0, 0.8, 0.0, 1.0])));

    let text = menu.to_json().unwrap();
    assert_eq!(ScreenDef::from_json(&text).unwrap(), menu);
    assert_eq!(
        ScreenDef::from_json(&text).unwrap().to_json().unwrap(),
        text
    );
}

#[test]
fn a_background_of_its_own_holds_in_all_states() {
    let mut def = ScreenDef {
        root: PartDef::new(Part::Button).with("background", "#f00"),
        ..ScreenDef::default()
    };
    let colored = |def: &ScreenDef| {
        let states = def.node().unwrap().states;
        let all = states.into_iter().flat_map(|(_, props)| props);
        all.filter(|prop| matches!(prop, Prop::Background(_)))
            .collect::<Vec<_>>()
    };
    assert_eq!(colored(&def), []);
    let hover = Values::from([("background".to_owned(), "#0f0".into())]);
    def.root.states.insert("hover".to_owned(), hover);
    let green = Prop::Background(Fill::plain([0.0, 1.0, 0.0, 1.0]));
    assert_eq!(colored(&def), [green]);
}

/// Texts of the languages are named by their keys and come out as they were.
#[test]
fn a_text_can_be_the_key_of_one() {
    let json = MENU
        .replace(r#""text": "Paused""#, r#""text": { "key": "pause.title" }"#)
        .replace(
            r##"{ "text": "12", "color""##,
            r##"{ "key": "coins", "values": { "count": 12, "who": "Ada" }, "color""##,
        )
        .replace(
            r#"{ "kind": "slider""#,
            r#"{ "kind": "field", "hint": { "key": "your.name" } }, { "kind": "slider""#,
        );
    let menu = ScreenDef::from_json(&json).unwrap();
    let title = &menu.root.children[0].text[0].text;
    assert_eq!(*title, words::live("pause.title", &Default::default()));
    let text = menu.to_json().unwrap();
    assert_eq!(ScreenDef::from_json(&text).unwrap(), menu);
    for piece in [
        "pause.title",
        "your.name",
        "coins",
        "\"count\": 12",
        "\"who\": \"Ada\"",
    ] {
        assert!(text.contains(piece), "{piece} is not in {text}");
    }
    assert!(!text.contains("\\u00"), "marks are only for programs");

    let wrong = |from: &str, to: &str| wrong(from, to);
    let error = wrong(r#""text": "Paused""#, r#""text": { "kez": "pause.title" }"#);
    assert!(
        error.contains("in the label `title`: a piece of text has no `text` and no `key`"),
        "{error}"
    );
    let error = wrong(
        r#""text": "Paused""#,
        r#""text": { "key": "a", "values": { "n": [] } }"#,
    );
    assert!(error.contains("the value `n` of `a`"), "{error}");
}

#[test]
fn mistakes_are_named() {
    let cases = [
        (
            "\"width\": 340",
            "\"wide\": 340",
            "in the column: in the button `resume`: a button has no `wide`",
        ),
        (
            "\"look\": \"choice\"",
            "\"look\": \"chioce\"",
            "in the column: in the button `resume`: there is no look `chioce`",
        ),
        (
            "\"name\": \"volume\"",
            "\"name\": \"title\"",
            "two parts are called `title`",
        ),
        (
            "\"kind\": \"slider\"",
            "\"kind\": \"knob\"",
            "there is no kind `knob`, only row",
        ),
        (
            "\"width\": 300",
            "\"columns\": 300",
            "in the look `choice`: a look has no `columns`",
        ),
        (
            "\"step\": 0.1",
            "\"max\": 0",
            "`min` has to be less than `max`",
        ),
        (
            "\"step\": 0.1",
            "\"children\": [{ \"kind\": \"row\" }]",
            "in the slider `volume`: nothing can be inside",
        ),
        (
            "\"color\": \"#fc0\", \"font\"",
            "\"width\": 3, \"font\"",
            "a piece of a label has no `width`",
        ),
        (
            "\"version\": 1",
            "\"version\": 2",
            "version 2 is not known here",
        ),
        (
            "\"layer\": 3",
            "\"layre\": 3",
            "there is no `layre` in a screen",
        ),
    ];
    for (from, to, says) in cases {
        let error = wrong(from, to);
        assert!(error.contains(says), "{error}");
    }
}

#[test]
fn files_can_get_other_names() {
    let mut menu = menu();
    let files: Vec<_> = menu.files().into_iter().collect();
    let named = |what, name: &str| (what, name.to_owned());
    assert_eq!(
        files,
        [
            named(FileUse::Picture, "../art/logo.png"),
            named(FileUse::Font, "fat.ttf")
        ]
    );
    menu.files_mut(&mut |_, file| {
        *file = file.rsplit('/').next().unwrap().replace('.', "_");
        Ok(())
    })
    .unwrap();
    let logo = &menu.node().unwrap().children[3].kind;
    assert!(matches!(logo, Kind::Image { asset, .. } if asset == "logo_png"));
    let refused = menu.files_mut(&mut |_, file| Err(format!("no {file}")));
    assert_eq!(refused, Err("no fat_ttf".to_owned()));
}

#[test]
fn an_image_without_a_picture_yet_asks_for_none() {
    let def = ScreenDef {
        root: PartDef::new(Part::Image),
        ..ScreenDef::default()
    };
    let node = def.node().unwrap();
    node.assets(&mut |name| panic!("asks for `{name}`"), &mut |_| {});
}

#[test]
fn an_editor_sees_where_every_part_is() {
    let def = ScreenDef {
        looks: [("big".to_owned(), LookDef::default())].into(),
        root: PartDef::new(Part::Stack).holding([
            PartDef::new(Part::Row)
                .named("box")
                .with("left", 100.0)
                .with("top", 50.0)
                .with("width", 200.0)
                .with("height", 100.0)
                .with("rotate", 90.0),
            PartDef::label("hello"),
        ]),
        ..ScreenDef::default()
    };
    let mut ui = Ui::default();
    ui.show("screen", def.node().unwrap(), Options::default());
    ui.frame(0.0, [960.0, 540.0]);
    let seen = ui.seen("screen");
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].rect, [0.0, 0.0, 960.0, 540.0]);
    let turned = &seen[1];
    assert_eq!(turned.key.as_deref(), Some("box"));
    assert_eq!(turned.rect, [50.0, 25.0, 100.0, 50.0]);
    // It stands upright now, around the same middle.
    assert!(turned.holds([100.0, 5.0]) && !turned.holds([60.0, 50.0]));
    let [first, ..] = turned.corners();
    assert!(
        (first[0] - 125.0).abs() < 0.01 && first[1].abs() < 0.01,
        "{first:?}"
    );
    assert_eq!(ui.seen("other"), []);
}

#[test]
fn values_of_a_part_are_plain_to_set() {
    let part = PartDef::new(Part::Slider)
        .with("value", 2.0)
        .with("disabled", true);
    assert_eq!(part.values["value"], Value::Number(2.0));
    let def = ScreenDef {
        root: part,
        ..ScreenDef::default()
    };
    let node = def.node().unwrap();
    assert!(node.disabled);
    // Never outside its ends.
    assert!(matches!(node.kind, Kind::Slider { value, .. } if value == 1.0));
}

#[test]
fn every_property_can_be_written_as_it_is_read() {
    let list = |values: &[Value]| Value::List(values.to_vec());
    let four = || Value::from([1.0, 2.0, 3.0, 4.5]);
    let shadow = || list(&["#12345678".into(), 4.0.into(), 1.0.into(), (-2.0).into()]);
    let cases: Vec<(&str, Value)> = vec![
        ("width", 12.5.into()),
        ("height", "50%".into()),
        ("min_width", "auto".into()),
        ("min_height", 1.0.into()),
        ("max_width", "33.5%".into()),
        ("max_height", 3.0.into()),
        ("aspect", 1.5.into()),
        ("grow", 1.0.into()),
        ("shrink", 0.0.into()),
        ("margin", four()),
        ("padding", four()),
        ("gap", [3.0, 4.0].into()),
        ("align", "baseline".into()),
        ("justify", "between".into()),
        ("align_self", "end".into()),
        ("wrap", true.into()),
        ("left", 1.0.into()),
        ("top", "2%".into()),
        ("right", 3.0.into()),
        ("bottom", 4.0.into()),
        ("clip", true.into()),
        (
            "background",
            list(&["#f00".into(), "#0080ff".into(), 45.0.into()]),
        ),
        ("border", 2.0.into()),
        ("border_color", "#f008".into()),
        ("radius", four()),
        ("shadow", shadow()),
        ("opacity", 0.5.into()),
        ("offset", [1.0, -2.0].into()),
        ("scale", 1.25.into()),
        ("rotate", (-30.0).into()),
        ("accent", "#fc0".into()),
        ("transition", 0.25.into()),
        ("ease", "in_out".into()),
        ("through", true.into()),
        ("color", "#123456".into()),
        ("text_size", 30.0.into()),
        ("weight", 700.0.into()),
        ("italic", true.into()),
        ("font", "fonts/a.ttf".into()),
        ("outline", 3.0.into()),
        ("outline_color", "#000".into()),
        ("text_shadow", shadow()),
        ("text_align", "center".into()),
        ("text_wrap", false.into()),
        ("mirror", false.into()),
    ];
    for (name, value) in cases {
        let prop = Prop::parse(name, &value).unwrap().unwrap();
        assert_eq!(prop.write(), Some((name, value)));
    }
}

fn seen(screen: &ScreenDef) -> std::collections::BTreeMap<String, [f32; 4]> {
    let mut ui = Ui::default();
    ui.show("screen", screen.node().unwrap(), Options::default());
    for _ in 0..60 {
        ui.frame(0.05, [1920.0, 1080.0]);
    }
    let named = |seen: game_ui::Seen| Some((seen.key?.to_string(), seen.rect));
    ui.seen("screen").into_iter().filter_map(named).collect()
}

/// A bar in a stack in a panel that is itself placed freely.
#[test]
fn a_free_part_is_placed_in_the_part_it_is_in() {
    let bar = PartDef::new(Part::Row)
        .named("bar")
        .with("left", 0.0)
        .with("top", 0.0)
        .with("bottom", 0.0)
        .with("width", "75%");
    let tray = PartDef::new(Part::Stack)
        .named("tray")
        .with("width", 200.0)
        .with("height", 20.0)
        .holding([bar]);
    let label = PartDef::label("Health").with("height", 30.0);
    let panel = PartDef::new(Part::Column)
        .with("left", 40.0)
        .with("bottom", 0.0)
        .with("width", 300.0)
        .with("align", "start")
        .holding([label, tray]);
    let screen = ScreenDef {
        root: PartDef::new(Part::Stack).holding([panel]),
        ..ScreenDef::default()
    };
    let seen = seen(&screen);
    assert_eq!(seen["tray"], [40.0, 1060.0, 200.0, 20.0]);
    assert_eq!(seen["bar"], [40.0, 1060.0, 150.0, 20.0]);
}

/// They are read, written the same way, and laid out within the display.
#[test]
fn every_ready_made_screen_works() {
    for (name, text) in game_ui::READY_MADE {
        let screen = ScreenDef::from_json(text).unwrap_or_else(|e| panic!("{name}: {e}"));
        let again = ScreenDef::from_json(&screen.to_json().unwrap()).unwrap();
        assert_eq!(again, screen, "{name}");
        assert_eq!(ScreenDef::ready_made(name).unwrap(), screen);
        for (part, [left, top, width, height]) in seen(&screen) {
            let inside = left >= 0.0 && left + width <= 1920.0 && top >= 0.0;
            assert!(inside && width > 0.0 && height > 0.0, "{name}: {part}");
        }
    }
    let display = seen(&ScreenDef::ready_made("Display").unwrap());
    // Shares of what is inside the border.
    assert_eq!(display["health"][2..], [282.0, 18.0]);
    assert_eq!(display["strength"][2..], [226.0, 18.0]);
}
