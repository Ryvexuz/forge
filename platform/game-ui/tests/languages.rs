//! Screens in the language of the player: which words and fonts they use, and that those of a
//! language that is read from the right are turned around.

use std::sync::Arc;

use game_ui::{
    Align, Change, Go, Input, Justify, Key, Kind, Node, Options, Prop, Seen, Size, Source,
    TextAlign, Ui, When,
};
use words::{Book, Language, Reader, Table, live};

const WIDTH: f32 = 1920.0;
const MODAL: Options = Options {
    layer: 0,
    modal: true,
    placed: false,
};

fn book() -> Arc<Book> {
    let tables = [
        r#"{ "format": "game-words", "version": 1, "language": "en", "source": true,
            "texts": { "start": "Start", "keys": "{n, plural, one {# key} other {# keys}}" } }"#,
        r#"{ "format": "game-words", "version": 1, "language": "de", "fonts": ["boxes"],
            "texts": { "start": "Anfangen", "keys": "{n, plural, one {# Schlüssel} other {# Schlüssel}}" } }"#,
        r#"{ "format": "game-words", "version": 1, "language": "he",
            "texts": { "start": "התחל" } }"#,
    ];
    let tables = tables.map(|json| Table::from_json(json).unwrap());
    Arc::new(Book::new(tables).unwrap())
}

fn reader(language: &str) -> Reader {
    Reader::new(book(), Some(Language::new(language).unwrap()))
}

fn show(node: Node, language: &str) -> Ui {
    let mut ui = Ui::default();
    ui.set_words(reader(language));
    ui.show("menu", node, MODAL);
    ui.frame(0.0, [WIDTH, 1080.0]);
    ui
}

fn units<const N: usize>(values: [f32; N]) -> [Size; N] {
    values.map(Size::Units)
}

fn sized(width: f32, height: f32) -> [Prop; 2] {
    let [width, height] = units([width, height]);
    [Prop::Width(width), Prop::Height(height)]
}

fn text_of(ui: &Ui) -> Vec<String> {
    ui.shown().into_iter().map(|shown| shown.text).collect()
}

#[test]
fn an_open_screen_follows_the_language() {
    let three = live("keys", &[("n".to_owned(), 3.0.into())].into());
    let node = Node::new(Kind::Column)
        .with([Prop::Align(Align::Start)])
        .holding([
            Node::text(live("start", &Default::default())).key("start"),
            Node::text(format!("({three})")),
            Node::text("as it is"),
        ]);
    let mut ui = show(node, "en");
    assert_eq!(text_of(&ui), ["Start", "(3 keys)", "as it is"]);
    let width = |ui: &Ui| ui.rect("menu", "start").unwrap()[2];
    let short = width(&ui);
    ui.set_words(reader("de"));
    ui.frame(0.0, [WIDTH, 1080.0]);
    assert_eq!(text_of(&ui), ["Anfangen", "(3 Schlüssel)", "as it is"]);
    assert!(width(&ui) > short * 1.3, "{} after {short}", width(&ui));
    // Without a text in Hebrew the source is shown.
    ui.set_words(reader("he"));
    ui.frame(0.0, [WIDTH, 1080.0]);
    assert_eq!(text_of(&ui)[1], "(3 keys)");
}

/// A bit of everything that has a side.
fn one_of_each() -> Node {
    let part = |width, height| Node::new(Kind::Column).with(sized(width, height));
    let row = Node::new(Kind::Row)
        .with([
            Prop::Padding([40.0, 5.0, 10.0, 0.0]),
            Prop::Gap([12.0, 7.0]),
            Prop::Wrap(true),
            Prop::Width(Size::Units(500.0)),
        ])
        .holding((0..9).map(|n| part(60.0 + 13.0 * n as f32, 30.0)));
    let grid = Node::new(Kind::Grid(3))
        .with(sized(301.0, 120.0))
        .with([Prop::Margin([25.0, 0.0, 3.0, 0.0])])
        .holding((0..5).map(|_| part(50.0, 20.0)));
    let stack = |justify| {
        Node::new(Kind::Stack)
            .with(sized(200.0, 60.0))
            .with([Prop::Justify(justify)])
            .holding([part(70.0, 20.0), part(30.0, 20.0)])
    };
    let free = part(300.0, 200.0)
        .with([
            Prop::Edge(0, Size::Units(700.0)),
            Prop::Edge(1, Size::Units(300.0)),
        ])
        .holding([
            part(40.0, 40.0).with([Prop::Edge(2, Size::Share(0.1))]),
            part(20.0, 40.0).with([Prop::Offset([15.0, 0.0])]),
        ]);
    let scroll = Node::new(Kind::Scroll { across: true })
        .with(sized(400.0, 50.0))
        .holding((0..8).map(|_| part(90.0, 40.0).with([Prop::Margin([0.0, 0.0, 10.0, 0.0])])));
    let between = Node::new(Kind::Row)
        .with(sized(600.0, 40.0))
        .with([Prop::Justify(Justify::Between)])
        .holding([part(100.0, 20.0), part(50.0, 20.0), part(10.0, 20.0)]);
    let ends = Node::new(Kind::Column)
        .with([Prop::Align(Align::End)])
        .holding([part(100.0, 20.0)]);
    Node::new(Kind::Column)
        .with([Prop::Align(Align::Start), Prop::Gap([4.0; 2])])
        .holding([
            row,
            grid,
            stack(Justify::Start),
            stack(Justify::Center),
            stack(Justify::End),
            scroll,
            between,
            ends.with([Prop::AlignSelf(Align::Stretch)]),
            free,
        ])
}

fn lefts_and_rights(seen: &[Seen]) -> Vec<[f32; 2]> {
    let corners = seen.iter().map(Seen::corners);
    corners
        .map(|c| [c[0][0], c[2][0]].map(f32::round))
        .collect()
}

#[test]
fn a_language_that_is_read_from_the_right_turns_the_screen_around() {
    let plain = show(one_of_each(), "en");
    let mut turned = show(one_of_each(), "he");
    let expected = lefts_and_rights(&plain.seen("menu"));
    let expected: Vec<_> = expected
        .iter()
        .map(|[l, r]| [WIDTH - r, WIDTH - l])
        .collect();
    let near = |ui: &Ui| {
        for (at, (a, b)) in lefts_and_rights(&ui.seen("menu"))
            .iter()
            .zip(&expected)
            .enumerate()
        {
            let close = a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 1.0);
            assert!(close, "part {at} is at {a:?} and not at {b:?}");
        }
    };
    assert_eq!(turned.seen("menu").len(), expected.len());
    near(&turned);

    // And back, while it is open.
    turned.set_words(reader("en"));
    turned.frame(0.0, [WIDTH, 1080.0]);
    assert_eq!(turned.seen("menu"), plain.seen("menu"));
}

#[test]
fn a_part_can_keep_its_sides() {
    let part = |key: &str| Node::new(Kind::Column).key(key).with(sized(100.0, 20.0));
    let row = |keys: [&str; 2]| Node::new(Kind::Row).holding(keys.map(part));
    let node = Node::new(Kind::Column).holding([
        row(["a", "b"]),
        Node::new(Kind::Column)
            .with([Prop::Mirror(false), Prop::Width(Size::Units(300.0))])
            .holding([row(["c", "d"])]),
    ]);
    let ui = show(node, "he");
    let left = |key| ui.rect("menu", key).unwrap()[0];
    assert_eq!([left("a"), left("b")], [1820.0, 1720.0]);
    // It is on the right itself, and what is in it runs from the left.
    assert_eq!([left("c"), left("d")], [1620.0, 1720.0]);
}

#[test]
fn a_list_to_the_side_scrolls_the_other_way() {
    let button = |n: usize| {
        Node::button(vec![])
            .key(&format!("b{n}"))
            .on(When::Press, 1)
            .with(sized(100.0, 40.0))
    };
    let list = Node::new(Kind::Scroll { across: true })
        .key("list")
        .with(sized(350.0, 60.0))
        .holding((0..10).map(button));
    let mut ui = show(Node::new(Kind::Row).holding([list]), "he");
    let left = |ui: &Ui, key: &str| ui.rect("menu", key).unwrap()[0];
    assert_eq!(left(&ui, "list"), WIDTH - 350.0);
    assert_eq!(left(&ui, "b0"), WIDTH - 100.0);
    // To the next ones, which are on the left, until the last can be seen.
    for _ in 0..9 {
        ui.input(&Input::Go(Go::Left, true));
        ui.input(&Input::Go(Go::Left, false));
        for _ in 0..60 {
            ui.frame(1.0 / 60.0, [WIDTH, 1080.0]);
        }
    }
    assert_eq!(left(&ui, "b9"), WIDTH - 350.0);
    // The bar has come along to the left.
    let bar = ui.paint().quads.last().unwrap().rect;
    let quads = ui.paint().quads;
    let bars = quads
        .iter()
        .filter(|q| q.source == Source::Plain && q.rect[3] < 10.0);
    assert!(bars.clone().any(|q| q.rect[0] == WIDTH - 350.0), "{bar:?}");
}

#[test]
fn controls_run_from_the_right() {
    let slider = Node::new(Kind::Slider {
        value: 0.0,
        min: 0.0,
        max: 100.0,
        step: 10.0,
    });
    let slider = slider.key("s").with(sized(420.0, 20.0));
    let slider = slider.with([Prop::AlignSelf(Align::Start)]);
    let node = Node::new(Kind::Column)
        .with([Prop::Align(Align::Start)])
        .holding([slider]);
    let mut ui = show(node, "he");
    let value = |ui: &Ui| match ui.value("menu", "s") {
        Some(Change::Value(value)) => value,
        other => panic!("{other:?}"),
    };
    // The knob is on the right now, and a quarter of the way from there is a quarter.
    let at = |share: f32| [WIDTH - 10.0 - 400.0 * share, 10.0];
    ui.input(&Input::Pointer(at(0.3)));
    ui.input(&Input::Button(true));
    ui.input(&Input::Button(false));
    assert_eq!(value(&ui), 30.0);
    ui.input(&Input::Go(Go::Left, true));
    ui.input(&Input::Go(Go::Left, false));
    assert_eq!(value(&ui), 40.0);
    ui.frame(0.0, [WIDTH, 1080.0]);
    let quads = ui.paint().quads;
    let knob = quads
        .iter()
        .find(|q| q.rect[2] == 16.0 && q.rect[3] == 16.0)
        .unwrap();
    assert_eq!(knob.rect[0] + 8.0, at(0.4)[0]);
}

/// Left and right end of all letters.
fn letters(ui: &mut Ui) -> [f32; 2] {
    let quads = ui.paint().quads;
    let letters = quads.iter().filter(|q| q.source == Source::Letters);
    let ends = letters.map(|q| [q.rect[0], q.rect[0] + q.rect[2]]);
    ends.reduce(|a, b| [a[0].min(b[0]), a[1].max(b[1])])
        .unwrap()
}

#[test]
fn texts_start_where_the_language_starts() {
    let label = |align| {
        let props = [
            Prop::Width(Size::Units(1000.0)),
            Prop::Padding([100.0, 0.0, 0.0, 0.0]),
            Prop::TextAlign(align),
        ];
        let node = Node::new(Kind::Column).with([Prop::Align(Align::Start)]);
        node.holding([Node::text(live("start", &Default::default())).with(props)])
    };
    let [_, right] = letters(&mut show(label(TextAlign::Start), "he"));
    // The padding on the side of the start is on the right.
    assert!((right - (WIDTH - 100.0)).abs() < 6.0, "{right}");
    let [left, _] = letters(&mut show(label(TextAlign::End), "he"));
    assert!((left - (WIDTH - 1000.0)).abs() < 6.0, "{left}");
}

#[test]
fn typing_works_in_both_directions() {
    let field = Node::new(Kind::Field {
        text: String::new(),
        hint: live("start", &Default::default()),
        limit: 200,
        secret: false,
    });
    let field = field.key("f").with(sized(300.0, 40.0));
    let node = Node::new(Kind::Column)
        .with([Prop::Align(Align::Start)])
        .holding([field]);
    let mut ui = show(node, "he");
    let [_, right] = letters(&mut ui);
    // Beside the border and the padding of a field.
    assert!(right > WIDTH - 26.0, "the hint is at {right}");
    ui.input(&Input::Text("שלום".into()));
    ui.frame(0.0, [WIDTH, 1080.0]);
    let [_, right] = letters(&mut ui);
    assert!(right > WIDTH - 26.0, "{right}");
    // To the left is towards the end of the text, so this goes back by one letter.
    ui.input(&Input::Key(Key::Right));
    ui.input(&Input::Key(Key::Backspace));
    assert_eq!(ui.value("menu", "f"), Some(Change::Text("שלם".into())));
    // More than fits: the end, where the mark is, can be seen.
    ui.input(&Input::Key(Key::End));
    ui.input(&Input::Text("אבגד ".repeat(12)));
    ui.frame(0.0, [WIDTH, 1080.0]);
    let quads = ui.paint().quads;
    let mark = quads
        .iter()
        .rfind(|q| q.source == Source::Plain && q.rect[2] == 2.0)
        .unwrap();
    assert!(
        mark.rect[0] >= WIDTH - 284.0 && mark.rect[0] < WIDTH - 270.0,
        "{:?}",
        mark.rect
    );
    // A click on a letter puts the mark there.
    ui.input(&Input::Pointer([WIDTH - 1.0, 20.0]));
    ui.input(&Input::Button(true));
    ui.input(&Input::Button(false));
    ui.input(&Input::Text("-".into()));
    let Some(Change::Text(text)) = ui.value("menu", "f") else {
        panic!("it is a field");
    };
    let at = text.find('-').unwrap();
    assert!(at > 20 && at < text.len() - 20, "{at} of {}", text.len());
}

/// A font of plain boxes, which are wider than any letter of the built-in one.
const BOXES: &[u8] = include_bytes!("../../text/tests/fonts/scripts.ttf");

#[test]
fn a_language_brings_its_font() {
    let node = |font: &str| {
        let label = Node::text("abc").key("t").with([Prop::Font(font.into())]);
        Node::new(Kind::Column)
            .with([Prop::Align(Align::Start)])
            .holding([label])
    };
    let width = |language, font: &str, late: bool| {
        let mut ui = Ui::default();
        if !late {
            ui.add_font("boxes", BOXES.to_vec()).unwrap();
        }
        ui.set_words(reader(language));
        ui.show("menu", node(font), Options::default());
        if late {
            ui.add_font("boxes", BOXES.to_vec()).unwrap();
        }
        ui.frame(0.0, [WIDTH, 1080.0]);
        ui.rect("menu", "t").unwrap()[2]
    };
    // Three boxes of half the size of the text.
    let boxes = 3.0 * 14.0;
    assert_ne!(width("en", "", false), boxes);
    assert_eq!(width("en", "boxes", false), boxes);
    assert_eq!(width("de", "", false), boxes);
    assert_eq!(
        width("de", "", true),
        boxes,
        "also when the font comes later"
    );
    // Letters that it does not have come from the built-in one, so that there are no gaps.
    let mut ui = Ui::default();
    ui.add_font("boxes", BOXES.to_vec()).unwrap();
    ui.set_words(reader("de"));
    ui.show("menu", Node::text("xyzß"), Options::default());
    ui.frame(0.0, [WIDTH, 1080.0]);
    assert_eq!(ui.paint().quads.len(), 4);
}
