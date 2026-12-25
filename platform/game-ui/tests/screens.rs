//! Screens as a player meets them: where things are, and what happens with pointer, keys and
//! gamepad.

use game_ui::{
    Align, Change, Fill, Fit, Go, Input, Justify, Key, Kind, Node, Options, Paint, Prop, Shown,
    Size, Source, State, TextAlign, Ui, Value, When,
};

const MODAL: Options = Options {
    layer: 0,
    modal: true,
    placed: false,
};

/// 1920 by 1080, so that units are pixels.
fn show(node: Node, options: Options) -> Ui {
    let mut ui = Ui::default();
    ui.show("menu", node, options);
    ui.frame(0.0, [1920.0, 1080.0]);
    ui
}

fn wait(ui: &mut Ui, seconds: f32) {
    for _ in 0..(seconds * 60.0).ceil() as usize {
        ui.frame(1.0 / 60.0, [1920.0, 1080.0]);
    }
}

fn sized(width: f32, height: f32) -> [Prop; 2] {
    [
        Prop::Width(Size::Units(width)),
        Prop::Height(Size::Units(height)),
    ]
}

fn button(key: &str, handler: u64) -> Node {
    Node::button(vec![Node::text(key)])
        .key(key)
        .on(When::Press, handler)
}

fn middle(ui: &Ui, key: &str) -> [f32; 2] {
    let [left, top, width, height] = ui.rect("menu", key).unwrap_or_else(|| panic!("no {key}"));
    [left + width / 2.0, top + height / 2.0]
}

fn click(ui: &mut Ui, at: [f32; 2]) {
    ui.input(&Input::Pointer(at));
    ui.input(&Input::Button(true));
    ui.input(&Input::Button(false));
}

fn handlers(ui: &mut Ui, when: When) -> Vec<u64> {
    let events = ui.take_events().into_iter();
    events
        .filter(|e| e.when == when)
        .map(|e| e.handler)
        .collect()
}

fn plain(paint: &Paint) -> Vec<[f32; 4]> {
    let quads = paint.quads.iter().filter(|q| q.source == Source::Plain);
    quads.map(|q| q.rect).collect()
}

#[test]
fn boxes_follow_the_rules_of_flex_boxes_and_grids() {
    let part = |key: &str| Node::new(Kind::Column).key(key);
    let row = Node::new(Kind::Row)
        .with(sized(600.0, 100.0))
        .with([Prop::Padding([10.0; 4]), Prop::Gap([20.0; 2])])
        .holding([
            part("fixed").with([Prop::Width(Size::Units(100.0))]),
            part("one").with([Prop::Grow(1.0)]),
            part("three").with([Prop::Grow(3.0)]),
        ]);
    let grid = Node::new(Kind::Grid(3)).with(sized(300.0, 200.0)).holding(
        ["a", "b", "c", "d"].map(|key| part(key).with([Prop::MinHeight(Size::Units(40.0))])),
    );
    let stack = Node::new(Kind::Stack)
        .with(sized(200.0, 100.0))
        .with([Prop::Align(Align::Center), Prop::Justify(Justify::Center)])
        .holding([
            part("back").with(sized(200.0, 100.0)),
            part("front").with(sized(50.0, 20.0)),
        ]);
    let corner = part("corner").with(sized(40.0, 30.0)).with([
        Prop::Edge(2, Size::Units(5.0)),
        Prop::Edge(3, Size::Share(0.1)),
    ]);
    let root = Node::new(Kind::Column)
        .with([Prop::Align(Align::Start)])
        .holding([row, grid, stack, corner]);
    let ui = show(root, Options::default());
    let rect = |key| ui.rect("menu", key).unwrap();
    assert_eq!(rect("fixed"), [10.0, 10.0, 100.0, 80.0]);
    // 440 are left after padding, gaps and the fixed one.
    assert_eq!(rect("one"), [130.0, 10.0, 110.0, 80.0]);
    assert_eq!(rect("three"), [260.0, 10.0, 330.0, 80.0]);
    assert_eq!(rect("b"), [100.0, 100.0, 100.0, 100.0]);
    assert_eq!(rect("d"), [0.0, 200.0, 100.0, 100.0]);
    assert_eq!(rect("back"), [0.0, 300.0, 200.0, 100.0]);
    assert_eq!(rect("front"), [75.0, 340.0, 50.0, 20.0]);
    assert_eq!(rect("corner"), [1875.0, 942.0, 40.0, 30.0]);
}

#[test]
fn a_screen_looks_the_same_at_every_resolution() {
    let node = Node::new(Kind::Column).holding([Node::new(Kind::Column)
        .key("box")
        .with(sized(200.0, 100.0))
        .with([
            Prop::Edge(3, Size::Units(0.0)),
            Prop::Edge(2, Size::Units(0.0)),
        ])]);
    let mut ui = show(node, Options::default());
    ui.frame(0.0, [3840.0, 2160.0]);
    assert_eq!(ui.rect("menu", "box"), Some([3440.0, 1960.0, 400.0, 200.0]));
    // A phone held upright gets what fits its width.
    ui.frame(0.0, [540.0, 960.0]);
    assert_eq!(ui.rect("menu", "box"), Some([440.0, 910.0, 100.0, 50.0]));
    ui.set_zoom(1.5);
    ui.frame(0.0, [540.0, 960.0]);
    assert_eq!(ui.rect("menu", "box"), Some([390.0, 885.0, 150.0, 75.0]));
}

#[test]
fn texts_wrap_line_up_and_show_every_script() {
    let long = "Many words that do not fit into one narrow line";
    let node = |text: &str, more: Vec<Prop>| {
        Node::new(Kind::Column)
            .with([Prop::Align(Align::Start)])
            .holding([Node::text(text).key("text").with(more)])
    };
    let size = |text: &str, more: Vec<Prop>| {
        let ui = show(node(text, more), Options::default());
        let [_, _, width, height] = ui.rect("menu", "text").unwrap();
        (width, height)
    };
    let (width, line) = size(long, vec![]);
    let (narrow, high) = size(long, vec![Prop::Width(Size::Units(200.0))]);
    assert_eq!(narrow, 200.0);
    assert!(high >= 3.0 * line, "{high} for lines of {line}");
    let one = size(
        long,
        vec![Prop::Width(Size::Units(200.0)), Prop::TextWrap(false)],
    );
    assert_eq!(one, (200.0, line));
    let (double, _) = size(long, vec![Prop::TextSize(56.0)]);
    assert!((double / width - 2.0).abs() < 0.05, "{double} to {width}");

    // The built-in font has more than ASCII, and all of it comes out as letters.
    for text in ["Größe", "Żółć", "Привет", "Ελλάδα", "→ € ½"] {
        let mut ui = show(node(text, vec![]), Options::default());
        let paint = ui.paint();
        let letters = text.chars().filter(|c| !c.is_whitespace()).count();
        assert_eq!(paint.quads.len(), letters, "{text}");
        let boxes = ui.fonts.has("") && paint.quads.iter().all(|q| q.rect[2] > 1.0);
        assert!(boxes, "{text}");
    }

    let ends = |align| {
        let more = vec![Prop::Width(Size::Units(1000.0)), Prop::TextAlign(align)];
        let mut ui = show(node("Hello", more), Options::default());
        let quads = ui.paint().quads;
        let last = quads.last().unwrap().rect;
        (quads[0].rect[0], last[0] + last[2])
    };
    let (start, center, end) = (
        ends(TextAlign::Start),
        ends(TextAlign::Center),
        ends(TextAlign::End),
    );
    assert!(start.0 < 6.0 && end.1 > 994.0, "{start:?} {end:?}");
    assert!((center.0 - (1000.0 - center.1)).abs() < 5.0, "{center:?}");
}

#[test]
fn letters_are_sharp_and_stay_in_the_picture_of_letters() {
    let mut ui = show(Node::text("Hello world"), Options::default());
    let paint = ui.paint();
    let side = ui.atlas().side() as f32;
    for quad in &paint.quads {
        let [left, top, width, height] = quad.rect;
        // One pixel of the atlas is one pixel of the screen, and lies on one.
        assert_eq!([left, top], [left.round(), top.round()]);
        let part = quad.part.map(|v| v * side);
        assert_eq!([width, height], [part[2], part[3]]);
        assert!(part[0] + part[2] <= side && part[1] + part[3] <= side);
    }
    let revision = ui.atlas().revision();
    ui.paint();
    assert_eq!(
        ui.atlas().revision(),
        revision,
        "known letters are not drawn again"
    );

    // Far more letters than fit at once: the atlas starts over and goes on.
    for size in (20..90).step_by(5) {
        let all: String = ('0'..='9').chain('A'..='Z').chain('a'..='z').collect();
        let text = Node::text(all).with([Prop::TextSize(size as f32 * 3.0), Prop::Outline(6.0)]);
        ui.show("menu", text, Options::default());
        ui.frame(0.0, [1920.0, 1080.0]);
        let quads = ui.paint().quads.len();
        assert_eq!(quads, 2 * 62, "at {size}");
        assert!(ui.atlas().side() <= 4096);
    }
}

#[test]
fn a_button_is_pressed_with_pointer_keys_or_gamepad() {
    let list = Node::new(Kind::Column)
        .with([Prop::Align(Align::Center), Prop::Gap([10.0; 2])])
        .on(When::Back, 99)
        .holding([button("Play", 1), button("Options", 2), button("Quit", 3)]);
    let mut ui = show(list, MODAL);
    let at = middle(&ui, "Options");
    assert!(ui.input(&Input::Pointer(at)));
    ui.input(&Input::Button(true));
    assert_eq!(
        handlers(&mut ui, When::Press),
        [0u64; 0],
        "it counts when it goes up"
    );
    ui.input(&Input::Button(false));
    assert_eq!(handlers(&mut ui, When::Press), [2]);
    // Pulling the pointer away before letting go takes it back.
    ui.input(&Input::Button(true));
    ui.input(&Input::Pointer([5.0, 5.0]));
    ui.input(&Input::Button(false));
    assert_eq!(handlers(&mut ui, When::Press), [0u64; 0]);

    let go = |ui: &mut Ui, go| {
        ui.input(&Input::Go(go, true));
        ui.input(&Input::Go(go, false));
    };
    let accept = |ui: &mut Ui| {
        ui.input(&Input::Accept(true));
        ui.input(&Input::Accept(false));
        handlers(ui, When::Press)
    };
    go(&mut ui, Go::Down);
    assert_eq!(accept(&mut ui), [3]);
    go(&mut ui, Go::Down);
    assert_eq!(accept(&mut ui), [1], "around the end");
    go(&mut ui, Go::Up);
    assert_eq!(accept(&mut ui), [3]);
    // Held, it goes on after a moment.
    ui.input(&Input::Go(Go::Up, true));
    wait(&mut ui, 0.3);
    assert_eq!(accept(&mut ui), [2]);
    ui.input(&Input::Go(Go::Up, true));
    wait(&mut ui, 0.45);
    ui.input(&Input::Go(Go::Up, false));
    wait(&mut ui, 1.0);
    assert_eq!(accept(&mut ui), [3], "one step and one repeat");
    ui.input(&Input::Back);
    assert_eq!(handlers(&mut ui, When::Back), [99]);
}

#[test]
fn directions_go_to_the_neighbour_one_sees() {
    let row = |keys: [&str; 3], first: u64| {
        let buttons = keys
            .into_iter()
            .zip(first..)
            .map(|(key, id)| button(key, id).with(sized(150.0, 60.0)));
        Node::new(Kind::Row)
            .with([Prop::Gap([10.0; 2])])
            .holding(buttons)
    };
    let root = Node::new(Kind::Column)
        .with([Prop::Gap([10.0; 2])])
        .holding([
            row(["a", "b", "c"], 1),
            row(["d", "e", "f"], 4),
            button("wide", 7).with(sized(470.0, 60.0)),
        ]);
    let mut ui = show(root, MODAL);
    let mut path = Vec::new();
    for go in [
        Go::Right,
        Go::Down,
        Go::Right,
        Go::Right,
        Go::Down,
        Go::Up,
        Go::Next,
        Go::Previous,
    ] {
        ui.input(&Input::Go(go, true));
        ui.input(&Input::Go(go, false));
        ui.input(&Input::Accept(true));
        ui.input(&Input::Accept(false));
        path.extend(handlers(&mut ui, When::Press));
    }
    // From f to the right around to d. From the wide one up to the middle.
    assert_eq!(path, [2, 5, 6, 4, 7, 5, 6, 5]);
}

#[test]
fn a_screen_in_front_keeps_input_from_the_one_behind() {
    let mut ui = show(
        button("Behind", 1).with(sized(400.0, 200.0)),
        Options::default(),
    );
    assert!(!ui.input(&Input::Go(Go::Down, true)), "the game steers");
    assert!(!ui.input(&Input::Accept(true)));
    assert!(!ui.input(&Input::Pointer([1000.0, 900.0])));
    click(&mut ui, [100.0, 100.0]);
    assert_eq!(handlers(&mut ui, When::Press), [1]);

    let front = Node::new(Kind::Column).holding([button("Yes", 2).with([
        Prop::Edge(0, Size::Units(1000.0)),
        Prop::Edge(1, Size::Units(500.0)),
    ])]);
    ui.show("sure", front, MODAL);
    ui.frame(0.0, [1920.0, 1080.0]);
    click(&mut ui, [100.0, 100.0]);
    assert_eq!(handlers(&mut ui, When::Press), [0u64; 0]);
    assert!(
        ui.input(&Input::Go(Go::Down, true)),
        "nothing reaches the game"
    );
    ui.close("sure");
    click(&mut ui, [100.0, 100.0]);
    assert_eq!(handlers(&mut ui, When::Press), [1]);
    // A lower layer stays behind although it comes later.
    let low = Options {
        layer: -1,
        ..Options::default()
    };
    ui.show("low", button("Low", 5).with(sized(400.0, 200.0)), low);
    ui.frame(0.0, [1920.0, 1080.0]);
    click(&mut ui, [100.0, 100.0]);
    assert_eq!(handlers(&mut ui, When::Press), [1]);
}

#[test]
fn a_new_description_keeps_what_the_player_did() {
    let menu = |title: &str, volume: f32, extra: bool| {
        let more = extra.then(|| button("New", 5));
        let kind = Kind::Slider {
            value: volume,
            min: 0.0,
            max: 10.0,
            step: 1.0,
        };
        Node::new(Kind::Column)
            .holding([Node::text(title)])
            .holding(more)
            .holding([
                Node::new(kind).key("volume").on(When::Change, 7),
                Node::new(Kind::Toggle { on: false })
                    .key("on")
                    .on(When::Change, 8),
            ])
    };
    let mut ui = show(menu("Options", 5.0, false), MODAL);
    ui.input(&Input::Go(Go::Right, true));
    ui.input(&Input::Go(Go::Right, true));
    let changes: Vec<_> = ui.take_events().into_iter().map(|e| e.change).collect();
    let value = |v| Some(Change::Value(v));
    assert_eq!(changes, [value(6.0), value(7.0)]);
    // The game says the same as before about the slider, and something new about the rest.
    ui.show("menu", menu("Other title", 5.0, true), MODAL);
    ui.frame(0.0, [1920.0, 1080.0]);
    assert_eq!(ui.value("menu", "volume"), value(7.0));
    ui.input(&Input::Go(Go::Left, true));
    assert_eq!(
        ui.value("menu", "volume"),
        value(6.0),
        "it has the focus still"
    );
    // Now the game sets another value.
    ui.show("menu", menu("Other title", 2.0, true), MODAL);
    assert_eq!(ui.value("menu", "volume"), value(2.0));

    let at = middle(&ui, "on");
    ui.take_events();
    click(&mut ui, at);
    assert_eq!(ui.value("menu", "on"), Some(Change::On(true)));
    assert_eq!(ui.take_events()[0].change, Some(Change::On(true)));

    // Dragging goes with the pointer, also outside, and in steps.
    let [left, top, width, height] = ui.rect("menu", "volume").unwrap();
    ui.input(&Input::Pointer([left + width / 2.0, top + height / 2.0]));
    ui.input(&Input::Button(true));
    assert_eq!(ui.value("menu", "volume"), value(5.0));
    ui.input(&Input::Pointer([left + width * 0.72, top + 500.0]));
    assert_eq!(ui.value("menu", "volume"), value(7.0));
    ui.input(&Input::Pointer([9999.0, 0.0]));
    ui.input(&Input::Button(false));
    assert_eq!(ui.value("menu", "volume"), value(10.0));
}

#[test]
fn typing_goes_into_the_field_in_use() {
    let field = Node::new(Kind::Field {
        text: "Ann".into(),
        hint: "Name".into(),
        limit: 8,
        secret: false,
    });
    let field = field.key("name").on(When::Change, 1).on(When::Submit, 2);
    let root = Node::new(Kind::Column)
        .with([Prop::Align(Align::Start)])
        .holding([field]);
    let ui = show(root.clone(), Options::default());
    assert!(!ui.is_typing(), "a display leaves the keys to the game");
    let menu = Options {
        modal: true,
        ..Options::default()
    };
    assert!(show(root.clone(), menu).is_typing(), "a menu takes them");
    let mut root = root;
    root.children[0].focus = true;
    let mut ui = show(root, Options::default());
    let typed = |ui: &mut Ui, text: &str| ui.input(&Input::Text(text.into()));
    assert!(ui.is_typing(), "the field asked for the focus");
    let [left, top, width, height] = ui.rect("menu", "name").unwrap();
    click(&mut ui, [900.0, 900.0]);
    assert!(
        !ui.is_typing() && !typed(&mut ui, "x"),
        "a click beside it ends that"
    );
    click(&mut ui, [left + width - 5.0, top + height / 2.0]);
    assert!(typed(&mut ui, "a\u{8}"));
    let text = |ui: &Ui| match ui.value("menu", "name") {
        Some(Change::Text(text)) => text,
        other => panic!("{other:?}"),
    };
    assert_eq!(text(&ui), "Anna");
    for key in [Key::Home, Key::Right, Key::Delete, Key::Delete] {
        ui.input(&Input::Key(key));
    }
    assert_eq!(text(&ui), "Aa");
    typed(&mut ui, "é");
    ui.input(&Input::Key(Key::Left));
    ui.input(&Input::Key(Key::Right));
    ui.input(&Input::Key(Key::Backspace));
    typed(&mut ui, "nnaliese 12345");
    assert_eq!(text(&ui), "Annaliea", "only so many characters");
    // At the front with the pointer.
    ui.frame(0.0, [1920.0, 1080.0]);
    click(&mut ui, [left + 14.0, top + height / 2.0]);
    ui.input(&Input::Key(Key::Backspace));
    ui.input(&Input::Key(Key::Delete));
    assert_eq!(text(&ui), "nnaliea");
    ui.take_events();
    ui.input(&Input::Key(Key::Enter));
    let events = ui.take_events();
    assert_eq!(events[0].when, When::Submit);
    assert_eq!(events[0].change, Some(Change::Text("nnaliea".into())));
}

#[test]
fn looks_change_smoothly_and_leaving_takes_its_time() {
    let red = Fill::plain([1.0, 0.0, 0.0, 1.0]);
    let blue = Fill::plain([0.0, 0.0, 1.0, 1.0]);
    let node = Node {
        states: vec![(State::Hover, vec![Prop::Background(blue)])],
        enter: vec![Prop::Opacity(0.0)],
        leave: vec![Prop::Offset([0.0, 100.0])],
        ..Node::new(Kind::Column)
    };
    let node = node
        .on(When::Press, 1)
        .with(sized(100.0, 100.0))
        .with([Prop::Background(red), Prop::Transition(0.5)])
        .with([Prop::Ease(game_ui::Ease::Linear)]);
    let mut ui = show(node.clone(), Options::default());
    let color = |ui: &mut Ui| ui.paint().quads.first().map(|q| q.colors[0]);
    let near = |a: Option<[f32; 4]>, b: [f32; 4]| {
        let a = a.unwrap();
        (0..4).all(|i| (a[i] - b[i]).abs() < 0.04)
    };
    assert_eq!(color(&mut ui), None, "it starts out of sight");
    wait(&mut ui, 0.25);
    assert!(near(color(&mut ui), [1.0, 0.0, 0.0, 0.5]));
    wait(&mut ui, 0.4);
    assert_eq!(color(&mut ui), Some([1.0, 0.0, 0.0, 1.0]));
    ui.input(&Input::Pointer([50.0, 50.0]));
    ui.frame(0.0, [1920.0, 1080.0]);
    wait(&mut ui, 0.25);
    assert!(near(color(&mut ui), [0.5, 0.0, 0.5, 1.0]));
    wait(&mut ui, 0.4);
    ui.close("menu");
    assert!(!ui.is_open("menu") && !ui.is_empty());
    ui.frame(0.0, [1920.0, 1080.0]);
    wait(&mut ui, 0.25);
    let place = ui.paint().quads[0].place.at([0.0, 0.0]);
    assert!((place[1] - 50.0).abs() < 5.0, "{place:?}");
    click(&mut ui, [50.0, 80.0]);
    assert_eq!(ui.take_events(), [], "it cannot be used any more");
    // Opened again meanwhile, it is a new one.
    wait(&mut ui, 0.4);
    assert!(ui.is_empty());
}

#[test]
fn a_child_that_leaves_stays_until_it_is_out() {
    let toast = |key: &str| Node {
        leave: vec![Prop::Opacity(0.0)],
        ..Node::text(key).key(key).with([Prop::Transition(0.2)])
    };
    let list = |keys: &[&str]| Node::new(Kind::Column).holding(keys.iter().map(|k| toast(k)));
    let mut ui = show(list(&["a", "b", "c"]), Options::default());
    let third = ui.rect("menu", "c").unwrap();
    ui.show("menu", list(&["a", "c"]), Options::default());
    ui.frame(1.0 / 60.0, [1920.0, 1080.0]);
    assert_eq!(ui.rect("menu", "c").unwrap(), third, "b is still there");
    wait(&mut ui, 0.3);
    assert_eq!(ui.rect("menu", "b"), None);
    assert!(ui.rect("menu", "c").unwrap()[1] < third[1]);
}

#[test]
fn long_lists_scroll_with_wheel_and_focus() {
    let entries = (0..20).map(|i| button(&format!("Entry {i}"), i).with(sized(300.0, 50.0)));
    let list = Node::new(Kind::Scroll { across: false })
        .key("list")
        .with(sized(320.0, 200.0))
        .holding(entries);
    let root = Node::new(Kind::Column)
        .with([Prop::Align(Align::Start)])
        .holding([list]);
    let mut ui = show(root, MODAL);
    let top = |ui: &Ui, i: u64| ui.rect("menu", &format!("Entry {i}")).unwrap()[1];
    assert_eq!(top(&ui, 19), 950.0, "they keep their size");
    ui.input(&Input::Pointer([100.0, 100.0]));
    ui.input(&Input::Wheel(-1.0));
    wait(&mut ui, 1.0);
    assert_eq!(top(&ui, 0), -120.0);
    // What is cut off cannot be clicked, and what is in view can.
    click(&mut ui, [100.0, 300.0]);
    assert_eq!(handlers(&mut ui, When::Press), [0u64; 0]);
    click(&mut ui, [100.0, 100.0]);
    assert_eq!(handlers(&mut ui, When::Press), [4]);
    let paint = ui.paint();
    let clip = paint.quads.iter().find_map(|q| q.clip).unwrap();
    assert_eq!(paint.clips[clip as usize].rect, [0.0, 0.0, 320.0, 200.0]);

    for _ in 0..5 {
        ui.input(&Input::Go(Go::Down, true));
        ui.input(&Input::Go(Go::Down, false));
    }
    wait(&mut ui, 1.0);
    let now = top(&ui, 9);
    assert!((0.0..=150.0).contains(&now), "the focus is in view: {now}");
    ui.input(&Input::Wheel(-100.0));
    wait(&mut ui, 1.0);
    assert_eq!(top(&ui, 19), 150.0, "the end is the end");
}

#[test]
fn turned_and_sized_boxes_are_hit_where_they_are_seen() {
    let node = Node::new(Kind::Column).holding([Node::new(Kind::Column)
        .key("bar")
        .on(When::Press, 1)
        .with(sized(400.0, 40.0))
        .with([
            Prop::Background(Fill::plain([1.0; 4])),
            Prop::Edge(0, Size::Units(300.0)),
            Prop::Edge(1, Size::Units(300.0)),
            Prop::Rotate(90.0),
            Prop::Scale(1.5),
        ])]);
    let mut ui = show(node, Options::default());
    // Around its middle at 500, 320 it stands 600 high and 60 wide.
    for (at, hit) in [
        ([500.0, 40.0], true),
        ([500.0, 600.0], true),
        ([525.0, 320.0], true),
        ([535.0, 320.0], false),
        ([350.0, 320.0], false),
    ] {
        click(&mut ui, at);
        assert_eq!(
            handlers(&mut ui, When::Press).len(),
            usize::from(hit),
            "{at:?}"
        );
    }
}

#[test]
fn pictures_fit_and_frames_keep_their_corners() {
    let image = |fit, width, height| {
        let kind = Kind::Image {
            asset: "frame".into(),
            fit,
            part: [0.0, 0.0, 1.0, 1.0],
        };
        let node = Node::new(Kind::Column)
            .with([Prop::Align(Align::Start)])
            .holding([Node::new(kind).key("image").with(sized(width, height))]);
        let mut ui = Ui::default();
        ui.add_image("frame", [200, 100]);
        ui.show("menu", node, Options::default());
        ui.frame(0.0, [1920.0, 1080.0]);
        let paint = ui.paint();
        assert_eq!(paint.images, ["frame"]);
        let quads = paint.quads.iter().map(|q| (q.rect, q.part));
        quads.collect::<Vec<_>>()
    };
    let whole = [0.0, 0.0, 1.0, 1.0];
    assert_eq!(
        image(Fit::Fill, 90.0, 90.0),
        [([0.0, 0.0, 90.0, 90.0], whole)]
    );
    assert_eq!(
        image(Fit::Contain, 90.0, 90.0),
        [([0.0, 22.5, 90.0, 45.0], whole)]
    );
    let half = [0.25, 0.0, 0.5, 1.0];
    assert_eq!(
        image(Fit::Cover, 90.0, 90.0),
        [([0.0, 0.0, 90.0, 90.0], half)]
    );
    let nine = image(Fit::Slices([20.0; 4]), 500.0, 300.0);
    assert_eq!(nine.len(), 9);
    let (corner, part) = nine[0];
    assert_eq!(
        (corner, part),
        ([0.0, 0.0, 20.0, 20.0], [0.0, 0.0, 0.1, 0.2])
    );
    assert_eq!(nine[4].0, [20.0, 20.0, 460.0, 260.0]);
    // Too small for the edges, they share the room.
    let small = image(Fit::Slices([20.0; 4]), 20.0, 20.0);
    assert_eq!(small[0].0, [0.0, 0.0, 10.0, 10.0]);
}

#[test]
fn a_placed_screen_follows_a_point() {
    let options = Options {
        placed: true,
        ..Options::default()
    };
    let bar = Node::new(Kind::Column)
        .with(sized(100.0, 12.0))
        .with([Prop::Background(Fill::plain([1.0, 0.0, 0.0, 1.0]))]);
    let mut ui = show(bar.key("bar"), options);
    assert!(ui.paint().quads.is_empty(), "nobody said where");
    ui.place("menu", Some([700.0, 400.0]));
    ui.frame(0.0, [1920.0, 1080.0]);
    assert_eq!(ui.rect("menu", "bar"), Some([650.0, 388.0, 100.0, 12.0]));
    assert_eq!(plain(&ui.paint()).len(), 1);
    ui.place("menu", None);
    assert!(ui.paint().quads.is_empty(), "behind the camera");
}

#[test]
fn properties_say_what_is_wrong_with_them() {
    let number = Value::Number;
    let text = |text: &str| Value::Text(text.to_owned());
    let read = |name: &str, value: Value| Prop::parse(name, &value);
    assert_eq!(
        read("width", text("50%")),
        Some(Ok(Prop::Width(Size::Share(0.5))))
    );
    assert_eq!(read("sparkle", number(1.0)), None);
    let gold = [1.0, 204.0 / 255.0, 0.0, 1.0];
    assert_eq!(read("color", text("#fc0")), Some(Ok(Prop::Color(gold))));
    let pair = Value::List(vec![text("#000"), text("#ffffff00"), number(0.0)]);
    let fill = Fill {
        from: [0.0, 0.0, 0.0, 1.0],
        to: [1.0, 1.0, 1.0, 0.0],
        angle: 0.0,
    };
    assert_eq!(read("background", pair), Some(Ok(Prop::Background(fill))));
    for (name, value, problem) in [
        (
            "width",
            text("wide"),
            "`width` needs a number, a share like \"50%\", or \"auto\"",
        ),
        (
            "align",
            text("middle"),
            "`align` has to be one of stretch, start, center, end, baseline",
        ),
        (
            "color",
            text("gold"),
            "`color` needs a colour like \"#ffcc00\" or {1, 0.8, 0}",
        ),
        (
            "gap",
            number(f32::NAN),
            "`gap` needs a number, not a number",
        ),
        (
            "text_size",
            number(0.0),
            "`text_size` has to be from 1 to 1000",
        ),
    ] {
        assert_eq!(read(name, value), Some(Err(problem.to_owned())));
    }
}

#[test]
fn what_is_shown_is_listed_with_its_text_and_whether_a_click_reaches_it() {
    let off = Node {
        disabled: true,
        ..button("Load", 2)
    };
    let menu = Node::new(Kind::Column).holding([Node::text("Forge"), button("Start", 1), off]);
    let mut ui = show(menu, MODAL);
    let short = |ui: &Ui| -> Vec<(String, bool)> {
        let all = ui.shown().into_iter();
        all.map(|Shown { text, usable, .. }| (text, usable))
            .collect()
    };
    let own = [("Forge", false), ("Start", true), ("Load", false)];
    let own = own.map(|(text, usable)| (text.to_owned(), usable));
    assert_eq!(short(&ui), own);
    let start = ui.shown().swap_remove(1);
    assert_eq!(start.key.as_deref(), Some("Start"));
    click(&mut ui, start.at);
    assert_eq!(handlers(&mut ui, When::Press), [1]);

    // Another menu in front keeps clicks away from it.
    ui.show("sure", Node::text("Sure?"), MODAL);
    ui.frame(0.0, [1920.0, 1080.0]);
    let behind = own.map(|(text, _)| (text, false));
    let all = [vec![("Sure?".to_owned(), false)], behind.to_vec()].concat();
    assert_eq!(short(&ui), all);
}
