//! Screens that scripts build, and what they hear when the player uses them.

mod common;

use common::{build, no_faults, printed, single, steps};
use foundation::vec::Vec3;
use game_script::headless::HeadlessGame;
use game_script::{ScreenOptions, ScreenPlace, ScriptValue};
use game_ui::{Color, Fill, Fit, Kind, Node, Prop, Size, State, When};

const RED: Color = [1.0, 0.0, 0.0, 1.0];

fn show(body: &str) -> HeadlessGame {
    single(&format!("function client_start() {body} end"))
}

fn root<'a>(game: &'a HeadlessGame, name: &str) -> &'a Node {
    &game.world().screens[name].0
}

/// What the script did wrong.
fn problem(body: &str) -> String {
    let mut game = show(body);
    steps(&mut game, 1);
    let faults = game.scripts_mut().take_faults();
    assert_eq!(faults.len(), 1, "{faults:?}");
    assert_eq!(faults[0].line, Some(1), "{}", faults[0]);
    faults[0].message.clone()
}

#[test]
fn tables_become_parts() {
    let mut game = show(
        r##"
        local lost = false
        ui.show("hud", ui.column { width = "50%", gap = { 4, 8 }, align = "center",
            ui.label { "Score ", { 12, color = "#ff0000", weight = 700 }, text_size = 40 },
            lost and ui.label("Lost"),
            nil,
            ui.row { key = "bar", opacity = 0.5, "plain", 7 },
            ui.image { "faces/one", width = 48, fit = "cover", part = { 0, 0, 0.5, 1 } },
            ui.image { "frame", slices = { 8, 8, 8, 8 } },
            ui.grid { columns = 3 },
            ui.scroll { across = true },
            ui.stack { background = { "#ff0000", vector.create(0, 0, 1), 45 } },
            ui.toggle { on = true },
            ui.slider { value = 30, min = 10, max = 20, step = 5 },
            ui.field { text = "Ann", hint = "Name", limit = 8 },
        }, { layer = -2 })
        "##,
    );
    steps(&mut game, 1);
    no_faults(&mut game);
    let options = game.world().screens["hud"].1;
    assert_eq!(
        options,
        ScreenOptions {
            layer: -2,
            ..ScreenOptions::default()
        }
    );
    let hud = root(&game, "hud");
    assert_eq!(hud.kind, Kind::Column);
    assert!(hud.props.contains(&Prop::Width(Size::Share(0.5))));
    assert!(hud.props.contains(&Prop::Gap([4.0, 8.0])));
    // What is `false` or missing takes no place.
    assert_eq!(hud.children.len(), 10);
    let Kind::Text(spans) = &hud.children[0].kind else {
        panic!("{:?}", hud.children[0]);
    };
    assert_eq!((&*spans[0].text, &*spans[1].text), ("Score ", "12"));
    assert_eq!(spans[1].props, [Prop::Color(RED), Prop::Weight(700)]);
    assert_eq!(hud.children[0].props, [Prop::TextSize(40.0)]);
    let bar = &hud.children[1];
    assert_eq!(bar.key.as_deref(), Some("bar"));
    assert_eq!(bar.children, [Node::text("plain"), Node::text("7")]);
    let image = |fit, asset: &str, part| Kind::Image {
        asset: asset.to_owned(),
        fit,
        part,
    };
    let half = image(Fit::Cover, "faces/one", [0.0, 0.0, 0.5, 1.0]);
    assert_eq!(hud.children[2].kind, half);
    let sliced = image(Fit::Slices([8.0; 4]), "frame", [0.0, 0.0, 1.0, 1.0]);
    assert_eq!(hud.children[3].kind, sliced);
    assert_eq!(hud.children[4].kind, Kind::Grid(3));
    assert_eq!(hud.children[5].kind, Kind::Scroll { across: true });
    let fill = Fill {
        from: RED,
        to: [0.0, 0.0, 1.0, 1.0],
        angle: 45.0,
    };
    assert_eq!(hud.children[6].props, [Prop::Background(fill)]);
    assert_eq!(hud.children[7].kind, Kind::Toggle { on: true });
    let slider = Kind::Slider {
        value: 20.0,
        min: 10.0,
        max: 20.0,
        step: 5.0,
    };
    assert_eq!(hud.children[8].kind, slider);
    let field = Kind::Field {
        text: "Ann".into(),
        hint: "Name".into(),
        limit: 8,
        secret: false,
    };
    assert_eq!(hud.children[9].kind, field);
}

#[test]
fn states_ways_in_and_out_and_places() {
    let mut game = show(
        r##"
        ui.show("sign", ui.button { key = "b", "Open", disabled = true, focus = true,
            hover = { scale = 1.1 }, disabled_style = { opacity = 0.2 },
            enter = { opacity = 0 }, leave = { offset = { 0, -20 } } },
            { on = entity, at = vector.create(0, 2, 0) })
        ui.show("red", ui.button { background = "#f00", hover = { background = "#f88" } })
        ui.show("spot", ui.label "Here", { at = vector.create(1, 2, 3) })
        "##,
    );
    steps(&mut game, 1);
    no_faults(&mut game);
    let sign = root(&game, "sign");
    assert!(sign.disabled && sign.focus);
    // After those a button has anyway, so they win.
    let last: Vec<_> = sign.states.iter().rev().take(2).cloned().collect();
    assert!(last.contains(&(State::Hover, vec![Prop::Scale(1.1)])));
    assert!(last.contains(&(State::Disabled, vec![Prop::Opacity(0.2)])));
    assert_eq!(sign.enter, [Prop::Opacity(0.0)]);
    assert_eq!(sign.leave, [Prop::Offset([0.0, -20.0])]);
    // The usual colours of a button under the pointer are for one without a colour.
    let colours = |game: &HeadlessGame, name: &str| {
        let states = root(game, name).states.iter();
        let props = states.flat_map(|(_, props)| props);
        props.filter(|p| matches!(p, Prop::Background(_))).count()
    };
    assert_eq!((colours(&game, "sign"), colours(&game, "red")), (2, 1));
    let place = |entity, x, y, z| {
        let at = Vec3::new(x, y, z);
        Some(ScreenPlace { entity, at })
    };
    let screens = &game.world().screens;
    assert_eq!(screens["sign"].1.place, place(Some(1), 0.0, 2.0, 0.0));
    assert_eq!(screens["spot"].1.place, place(None, 1.0, 2.0, 3.0));
}

#[test]
fn functions_run_in_the_next_step_and_may_change_the_game() {
    let mut game = single(
        r##"
        local volume, name = 0, ""
        local function menu()
            ui.show("menu", ui.column {
                ui.button { key = "go", "Go on", on_press = function()
                    print("pressed", ui.is_open("menu"))
                    entity:set("paused", false)
                    task.wait(0.05)
                    print("later")
                    ui.close("menu")
                    print(ui.is_open("menu"))
                end },
                ui.slider { key = "volume", value = volume, on_change = function(v) volume = v; print(v); menu() end },
                ui.toggle { key = "sound", on_change = function(on) print(on) end },
                ui.field { key = "name", on_submit = function(text) name = text; print(text) end },
            }, { modal = true })
        end
        function start() menu() end
        "##,
    );
    steps(&mut game, 1);
    no_faults(&mut game);
    assert!(game.world().screens["menu"].1.modal);
    let mut act = |key: &str, when, value| game.use_screen("menu", key, when, value).unwrap();
    act("volume", When::Change, Some(ScriptValue::Number(0.5)));
    // The first one replaces the screen, but what was done to the old one still counts.
    act("sound", When::Change, Some(ScriptValue::Bool(true)));
    act(
        "name",
        When::Submit,
        Some(ScriptValue::Text("Ann".to_owned())),
    );
    act("go", When::Press, None);
    assert_eq!(printed(&game), [""; 0]);
    steps(&mut game, 1);
    let first = ["0.5", "true", "Ann", "pressed true"];
    assert_eq!(printed(&game), first);
    steps(&mut game, 5);
    no_faults(&mut game);
    assert_eq!(printed(&game)[4..], ["later", "false"]);
    assert!(game.world().screens.is_empty());
}

#[test]
fn screens_go_away_with_their_script() {
    let mut game = build()
        .script(
            "a",
            r#"
            function start() ui.show("a", ui.button { key = "b", "x", on_press = function() print("no") end }) end
            function on_event(name) if name == "end" then entity:destroy() end end"#,
        )
        .script(
            "b",
            r#"
            function start()
                ui.show("b", ui.button { key = "b", "x", on_press = function() error("oh") end })
                task.delay(0.1, function() world.broadcast("end") end)
            end"#,
        )
        .entity(1, "a")
        .entity(2, "b")
        .start();
    steps(&mut game, 1);
    assert_eq!(game.world().screens.len(), 2);
    steps(&mut game, 8);
    no_faults(&mut game);
    let names = |game: &HeadlessGame| game.world().screens.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&game), ["b"]);
    // A menu of a script that has stopped could never be closed.
    game.use_screen("b", "b", When::Press, None).unwrap();
    steps(&mut game, 1);
    assert_eq!(game.scripts_mut().take_faults().len(), 1);
    assert_eq!(names(&game), [""; 0]);
}

#[test]
fn mistakes_say_where_they_are() {
    let cases = [
        (
            "ui.show('a', ui.column { ui.row { key = 'top', colour = 'red' } })",
            "in the column: in the row `top`: a row has no `colour`",
        ),
        (
            "ui.show('a', ui.label { 'x', color = 'red' })",
            "in the label: `color` needs a colour like \"#ffcc00\" or {1, 0.8, 0}",
        ),
        (
            "ui.show('a', ui.label { { 'x', width = 3 } })",
            "in the label: a piece of a label has no `width`",
        ),
        (
            "ui.show('a', ui.button { hover = { on_press = print } })",
            "in the button: `on_press` cannot be a function",
        ),
        (
            "ui.show('a', ui.button { on_press = 'x' })",
            "in the button: `on_press` needs a function, not a string",
        ),
        (
            "ui.show('a', ui.slider { min = 3, max = 2 })",
            "in the slider: `min` has to be less than `max`",
        ),
        (
            "ui.show('a', ui.toggle { 'x' })",
            "in the toggle: it takes only named entries, nothing can be inside",
        ),
        (
            "ui.show('a', ui.column { { 'x' } })",
            "in the column: a plain table is no part of a screen; it has to go through one of ui.row",
        ),
        (
            "ui.show('a', ui.column { true })",
            "in the column: a boolean is no part of a screen",
        ),
        (
            "ui.show('a', ui.label 'x', { model = true })",
            "there is no option `model`, only layer, modal, on, at",
        ),
        (
            "local all = ui.column {}; all[1] = all; ui.show('a', all)",
            "the screen is too large",
        ),
    ];
    for (body, wanted) in cases {
        let found = problem(body);
        assert!(found.contains(wanted), "{body}: {found}");
    }
}

#[test]
fn a_huge_screen_stops_at_the_work_limit() {
    let mut game = show(
        "local items = {}; for i = 1, 4000 do items[i] = ui.label(i) end
        for i = 1, 1000 do ui.show('a', ui.column(items)) end",
    );
    steps(&mut game, 1);
    let faults = game.scripts_mut().take_faults();
    assert_eq!(faults[0].kind, game_script::FaultKind::Budget, "{faults:?}");
}

const PAUSE: &str = r##"{
  "format": "game-screen", "version": 1, "layer": 5, "modal": true,
  "looks": { "choice": { "text_size": 32, "hover": { "scale": 1.05, "color": "#f00" } } },
  "root": { "kind": "column", "children": [
    { "kind": "label", "name": "score", "text": ["Score ", { "text": "0", "weight": 700 }], "text_size": 40 },
    { "kind": "button", "name": "resume", "look": "choice",
      "children": [{ "kind": "label", "name": "resume_text", "text": "Go On" }] },
    { "kind": "image", "name": "face", "picture": "one" },
    { "kind": "row", "name": "list" },
    { "kind": "slider", "name": "volume", "value": 0.5 }
  ] }
}"##;

fn with_file(body: &str) -> HeadlessGame {
    let mut game = show(body);
    let pause = game_ui::ScreenDef::from_json(PAUSE).unwrap();
    let world = game.parts().1;
    world.screen_files.insert("pause".to_owned(), pause.into());
    game
}

#[test]
fn a_screen_from_a_file_opens_as_it_is() {
    let mut game = with_file(r#"ui.open("pause")"#);
    steps(&mut game, 1);
    no_faults(&mut game);
    let (node, options) = &game.world().screens["pause"];
    let place = None;
    assert_eq!(
        *options,
        ScreenOptions {
            layer: 5,
            modal: true,
            place
        }
    );
    let file = game_ui::ScreenDef::from_json(PAUSE)
        .unwrap()
        .node()
        .unwrap();
    assert_eq!(*node, file);
}

#[test]
fn scripts_fill_in_the_parts_of_a_file_by_name() {
    let mut game = with_file(
        r##"
        ui.open("pause", {
            score = { "Score ", 12 },
            resume = { on_press = function() ui.close("p") print("go on") end, hover = { scale = 2 } },
            resume_text = "Back to it",
            face = "two",
            list = { gap = 4, "a", ui.part("pause", { resume = false, volume = false, score = ui.label "own" }) },
            volume = { value = 0.75, on_change = function(v) print(v) end },
        }, { name = "p", modal = false })
        "##,
    );
    steps(&mut game, 1);
    no_faults(&mut game);
    let options = game.world().screens["p"].1;
    assert_eq!((options.layer, options.modal), (5, false));
    let node = root(&game, "p");
    let text = |node: &Node| match &node.kind {
        Kind::Text(spans) => spans.iter().map(|s| &*s.text).collect::<String>(),
        other => panic!("{other:?}"),
    };
    let [score, resume, face, list, volume] = &node.children[..] else {
        panic!("{node:?}");
    };
    assert_eq!(text(score), "Score 12");
    assert_eq!(score.props, [Prop::TextSize(40.0)]);
    assert_eq!(text(&resume.children[0]), "Back to it");
    let (_, hover) = resume
        .states
        .iter()
        .rfind(|(s, _)| *s == State::Hover)
        .unwrap();
    assert!(hover.contains(&Prop::Scale(2.0)) && hover.contains(&Prop::Color(RED)));
    assert!(matches!(&face.kind, Kind::Image { asset, .. } if asset == "two"));
    assert_eq!(list.props, [Prop::Gap([4.0; 2])]);
    assert_eq!(text(&list.children[0]), "a");
    let inner = &list.children[1];
    assert_eq!(inner.children.len(), 3, "two are left out");
    assert_eq!(text(&inner.children[0]), "own");
    assert_eq!(inner.children[0].key.as_deref(), Some("score"));
    assert!(matches!(volume.kind, Kind::Slider { value, .. } if value == 0.75));

    game.use_screen("p", "volume", When::Change, Some(ScriptValue::Number(0.25)))
        .unwrap();
    game.use_screen("p", "resume", When::Press, None).unwrap();
    steps(&mut game, 1);
    no_faults(&mut game);
    assert_eq!(printed(&game), ["0.25", "go on"]);
    assert!(!game.world().screens.contains_key("p"));
}

#[test]
fn mistakes_with_files_say_what_there_is() {
    let says = |body: &str| {
        let mut game = with_file(body);
        steps(&mut game, 1);
        let faults = game.scripts_mut().take_faults();
        assert_eq!(faults.len(), 1, "{faults:?}");
        faults[0].message.clone()
    };
    let error = says(r#"ui.open("pause", { resum = false })"#);
    assert!(
        error.contains("the screen `pause` has no part `resum`, only `score`, `resume`"),
        "{error}"
    );
    let error = says(r#"ui.open("paus")"#);
    assert!(error.contains("the level has no screen `paus`"), "{error}");
    let error = says(r#"ui.open("pause", { resume = { colour = "red" } })"#);
    assert!(
        error.contains("in the button `resume`: a button has no `colour`"),
        "{error}"
    );
    let error = says(r#"ui.open("pause", { score = function() end })"#);
    assert!(
        error.contains("part `score` cannot become a function"),
        "{error}"
    );
}
