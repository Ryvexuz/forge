//! Hooks, their order, events, timers, contacts, prefabs and parameters.

mod common;

use common::{build, cube, fault, no_faults, printed, script, single, steps, warnings};
use foundation::vec::Vec3;
use game_script::{
    CameraChange, Coloring, EffectChange, LightChange, Look, MaterialChange, PlantFound,
    ScriptBinding, ScriptValue, TaskState,
};
use live_link::level_document::{Asset, AssetKind, Body, Components, Value};

#[test]
fn a_step_runs_in_the_documented_order() {
    let source = r#"
        local me = entity.id
        print("load", me)
        function start()
            print("start", me)
            world.broadcast("hello", me)
            task.delay(0, print, "timer", me)
        end
        function on_event(name, data, sender) print("event", me, name, data, sender.id) end
        function fixed_update(dt) print("fixed", me) end
        function frame_update(dt) print("frame", me) end
    "#;
    // Added in the wrong order on purpose.
    let mut game = build()
        .script("a", source)
        .entity(2, "a")
        .entity(1, "a")
        .start();
    steps(&mut game, 2);
    no_faults(&mut game);
    let expected = [
        "load 1",
        "load 2",
        "start 1",
        "start 2",
        "fixed 1",
        "fixed 2",
        "frame 1",
        "frame 2",
        "event 1 hello 1 1",
        "event 2 hello 1 1",
        "event 1 hello 2 2",
        "event 2 hello 2 2",
        "timer 1",
        "timer 2",
        "fixed 1",
        "fixed 2",
        "frame 1",
        "frame 2",
    ];
    assert_eq!(printed(&game), expected);
}

#[test]
fn events_carry_copies_of_data() {
    let mut game = build()
        .script(
            "a",
            r#"
            function start()
                local other = world.find("E2")
                local data = { list = { 1, 2.5, "x" }, at = vector.create(1, 2, 3), who = entity, deep = { on = true } }
                other:send("data", data)
                data.list[1] = "changed later"
                other:send("nothing")
            end"#,
        )
        .script(
            "b",
            r#"
            function on_event(name, data, sender)
                if name == "nothing" then print(data) return end
                print(#data.list, data.list[1], data.list[2], data.list[3], data.at.z, data.who.name, data.deep.on)
                print(sender == data.who, sender ~= entity)
            end"#,
        )
        .entity(1, "a")
        .entity(2, "b")
        .start();
    steps(&mut game, 2);
    no_faults(&mut game);
    assert_eq!(printed(&game), ["3 1 2.5 x 3 E1 true", "true true", "nil"]);

    for (data, message) in [
        ("{ f = print }", "in `f`: a function cannot be copied"),
        (
            "{ 1, nil, 3, x = 1 }",
            "a table must be either a list or have only text keys",
        ),
        (
            "(function() local t = {} t.t = t return t end)()",
            "the table is too large to copy",
        ),
        ("coroutine.create(print)", "a thread cannot be copied"),
    ] {
        let mut game = single(&format!(
            "function start() world.broadcast('x', {data}) end"
        ));
        steps(&mut game, 1);
        let fault = fault(&mut game);
        assert!(fault.message.contains(message), "{data}: {fault}");
    }
}

#[test]
fn timers_and_waiting_tasks_keep_time() {
    let mut game = single(
        r#"
        local function log(what) print(what, math.round(world.time() * 60)) end
        function start()
            task.delay(0.5, log, "delay")
            local beats = 0
            task.every(0.25, function()
                beats += 1
                log("every")
                return beats < 3
            end)
            local never = task.delay(0.1, log, "never")
            print(task.cancel(never), task.cancel(never))
            task.spawn(function(word)
                log(word)
                task.wait(1)
                log("waited")
                task.wait()
                log("next step")
            end, "now")
            log("after spawn")
        end"#,
    );
    steps(&mut game, 120);
    no_faults(&mut game);
    let expected = [
        "true false",
        "now 1",
        "after spawn 1",
        "every 16",
        "delay 31",
        "every 31",
        "every 46",
        "waited 61",
        "next step 62",
    ];
    assert_eq!(printed(&game), expected);
}

#[test]
fn contacts_reach_both_sides() {
    let show = r#"
        function on_trigger_enter(other) print(entity.name, "enter", other.name) end
        function on_trigger_exit(other) print(entity.name, "exit", other.name) end
        function on_collision(other, hit)
            print(entity.name, "hit", other.name, hit.normal.x, hit.impulse)
        end"#;
    let mover = r#"
        function start() entity.velocity = vector.create(6, 0, 0) end
    "#;
    let body = |name: &str, body| Components {
        collider: Some(cube(body)),
        ..script(name)
    };
    let mut game = build()
        .script("show", show)
        .script("mover", &format!("{mover}{show}"))
        .with(1, body("mover", Body::Dynamic { mass: 2.0 }), [0.0; 3])
        .with(2, body("show", Body::Sensor), [3.0, 0.0, 0.0])
        .with(3, body("show", Body::Static), [8.0, 0.0, 0.0])
        .start();
    steps(&mut game, 120);
    no_faults(&mut game);
    let expected = [
        "E1 enter E2",
        "E2 enter E1",
        "E1 exit E2",
        "E2 exit E1",
        "E1 hit E3 -1 12",
        "E3 hit E1 1 12",
    ];
    assert_eq!(printed(&game), expected);
}

#[test]
fn prefabs_spawn_and_go_with_their_children() {
    let part = r#"
        function start() print("start", entity.name, entity:get("size"), entity.parent) end
        function fixed_update() print("alive", entity.name) end
        function on_destroy() print("end", entity.name) end
    "#;
    let spawner = r#"
        local made
        function start()
            made = world.spawn("box", vector.create(1, 2, 3), { properties = { size = 5 } })
            print(made.position, made.valid, #world.find_all("part"))
        end
        function fixed_update()
            if math.round(world.time() * 60) == 3 then
                made:destroy()
                made:destroy()
                print(made.valid)
                -- Gone before it ever starts.
                world.spawn("box", vector.zero):destroy()
            elseif not made.valid then
                print(made.name)
            end
        end"#;
    let mut node = script("part");
    node.tags.insert("part".to_owned());
    let mut game = build()
        .script("part", part)
        .script("spawner", spawner)
        .prefab("box", vec![node.clone(), node])
        .entity(1, "spawner")
        .start();
    steps(&mut game, 4);
    let fault = fault(&mut game);
    assert!(fault.message.ends_with("no longer exists"), "{fault}");
    let root = 1_u64 << 50;
    let expected = [
        "1, 2, 3 true 2".to_owned(),
        "start box 1 5 nil".to_owned(),
        format!("start box 2 nil Entity({root}, box 1)"),
        "alive box 1".to_owned(),
        "alive box 2".to_owned(),
        "false".to_owned(),
        "end box 1".to_owned(),
        "end box 2".to_owned(),
    ];
    assert_eq!(printed(&game), expected);
    assert!(game.world().names_with_tag("part").is_empty());
}

#[test]
fn parameters_have_types_and_defaults() {
    let source = r#"
        local p = parameters({ speed = 1, label = "none", target = entity })
        function start() print(p.speed, p.label, p.target.name) end
    "#;
    let mut game = build()
        .script("a", source)
        .entity(1, "a")
        .entity(2, "a")
        .param(2, "speed", Value::Number(3.0))
        .param(2, "target", Value::Entity(1))
        .entity(3, "a")
        .param(3, "speed", Value::Text("fast".into()))
        .entity(4, "a")
        .param(4, "sped", Value::Number(2.0))
        .start();
    steps(&mut game, 1);
    let fault = fault(&mut game);
    assert_eq!(fault.entity, Some(3));
    assert_eq!(
        fault.message,
        "parameter `speed` must be a number, but the level sets a string"
    );
    assert_eq!((fault.file.as_str(), fault.line), ("a.luau", Some(2)));
    assert_eq!(printed(&game), ["1 none E1", "3 none E1", "1 none E4"]);
    assert!(
        warnings(&game)[0].contains("`sped`"),
        "{:?}",
        warnings(&game)
    );
    let declared = game.scripts().declared_parameters("a.luau").unwrap();
    assert_eq!(declared["speed"], ScriptValue::Number(1.0));
}

#[test]
fn effects_start_at_a_place_or_on_an_entity_and_can_be_stopped() {
    let code = r#"
function start()
    effects.play("dust", {
        at = vector.create(1, 2, 3), direction = vector.create(0, 0, -4),
        amount = 2, tint = vector.create(1, 0.5, 0), opacity = 0.25,
    })
    local fire = effects.play("dust", { on = entity })
    effects.play("dust", { on = entity, at = vector.create(0, 1, 0), direction = vector.create(0, -1, 0) })
    effects.stop(fire)
end"#;
    let mut builder = build().script("a", code).entity(1, "a");
    let dust = Asset {
        kind: AssetKind::Effect,
        path: "dust.bsfx".to_owned(),
        sha256: "0".repeat(64),
        bytes: 1,
    };
    builder.level.assets.insert("dust".to_owned(), dust);
    let mut game = builder.start();
    steps(&mut game, 1);
    no_faults(&mut game);
    let playing: Vec<_> = game.world().effects.values().collect();
    let [free, on] = playing[..] else {
        panic!("{playing:?}");
    };
    assert_eq!((free.entity, free.at), (None, Vec3::new(1.0, 2.0, 3.0)));
    assert_eq!((free.amount, free.size), (2.0, 1.0));
    assert_eq!(free.tint, [1.0, 0.5, 0.0, 0.25]);
    let up = free.rotation.rotate_vec(Vec3::Y);
    assert!((up - Vec3::new(0.0, 0.0, -1.0)).length() < 1e-6, "{up:?}");
    assert_eq!((on.entity, on.at), (Some(1), Vec3::Y));
    let up = on.rotation.rotate_vec(Vec3::Y);
    assert!((up + Vec3::Y).length() < 1e-6, "{up:?}");
}

#[test]
fn marks_go_where_something_hit_and_tracks_grow() {
    let code = r#"
function start()
    decals.place("hole", { at = vector.create(1, 2, 3), normal = vector.create(0, 0, 5), on = entity, turn = 90 })
    local gone = decals.place("hole", { at = vector.zero, size = 2, opacity = 0.5, seconds = 0 })
    decals.remove(gone)
    decals.place("hole", { at = vector.zero, size = 2, opacity = 0.5, seconds = 0 })
    local track = decals.track("hole", { width = 0.2 })
    decals.extend(track, vector.zero)
    decals.extend(track, vector.create(1, 0, 0), vector.create(0, 2, 0), 7)
    decals.finish(track)
    decals.extend(track, vector.create(2, 0, 0))
end"#;
    let hole = |code: &str| {
        let mut builder = build().script("a", code).entity(1, "a");
        let hole = Asset {
            kind: AssetKind::Decal,
            path: "hole.bsdecal".to_owned(),
            sha256: "0".repeat(64),
            bytes: 1,
        };
        builder.level.assets.insert("hole".to_owned(), hole);
        let mut game = builder.start();
        steps(&mut game, 1);
        game
    };
    let mut game = hole(code);
    no_faults(&mut game);
    let world = game.world();
    let marks: Vec<_> = world.decals.values().collect();
    let [on, free] = marks[..] else {
        panic!("{marks:?}");
    };
    assert_eq!((on.entity, on.at), (Some(1), Vec3::new(1.0, 2.0, 3.0)));
    assert_eq!((on.normal, on.seconds), (Vec3::Z, None));
    assert!((on.turn - std::f32::consts::FRAC_PI_2).abs() < 1e-6 && on.everyone);
    assert_eq!((free.entity, free.normal, free.size), (None, Vec3::Y, 2.0));
    assert_eq!((free.tint, free.seconds), ([1.0, 1.0, 1.0, 0.5], Some(0.0)));
    let tracks: Vec<_> = world.tracks.values().collect();
    let [(request, places, finished)] = tracks[..] else {
        panic!("{tracks:?}");
    };
    assert_eq!((request.width, *finished), (Some(0.2), true));
    assert_eq!(
        places[..],
        [(Vec3::ZERO, Vec3::Y, 1.0), (Vec3::X, Vec3::Y, 1.0)]
    );
    for (call, problem) in [
        ("decals.place('hole', {})", "say where with `at`"),
        (
            "decals.place('dust', { at = vector.zero })",
            "no decal `dust`",
        ),
        (
            "decals.place('hole', { at = vector.zero, size = 0 })",
            "more than 0",
        ),
        (
            "decals.place('hole', { at = vector.zero, normal = vector.zero })",
            "the normal must not be zero",
        ),
        ("decals.track('dust')", "no decal `dust`"),
    ] {
        let mut game = hole(&format!("function start() {call} end"));
        let fault = fault(&mut game);
        assert!(fault.message.contains(problem), "{call}: {fault}");
    }
}

#[test]
fn looks_change_for_everybody_or_only_here() {
    let code = r#"
function start()
    entity.visible = false
    print(entity.visible, entity:light())
    entity:set_light({ on = false, color = vector.create(1, -1, 0), range = 4 })
    entity:set_light()
    entity:set_camera({ fov = 200, focus = 3 })
    entity:set_camera()
    entity:set_tint(vector.create(0.5, 1, 1))
    entity:set_effect({ on = true, amount = 3, opacity = 2 })
    effects.change(7, { size = 2 })
    entity:set_glow(nil)
    entity:set_glow(vector.create(2, 0, 0), { material = "barrel", seconds = 1.5 })
    entity:set_material("rust", { on = "barrel" })
    entity:set_material("")
    entity:set_material()
    entity:set_material_value("amount", 1, { seconds = 2 })
    entity:set_material_value("paint", vector.create(1, 0, 0), { on = "barrel" })
    entity:set_material_value("paint", { 1, 0, 0, 0.5 })
    entity:set_material_value("paint")
end
function frame_update() if not shown then shown = true entity.visible = true end end"#;
    let mut builder = build().script("a", code).entity(1, "a");
    let rust = Asset {
        kind: AssetKind::Material,
        path: "rust.bsmat".to_owned(),
        sha256: "0".repeat(64),
        bytes: 1,
    };
    builder.level.assets.insert("rust".to_owned(), rust);
    let mut game = builder.start();
    steps(&mut game, 1);
    no_faults(&mut game);
    let light = LightChange {
        on: Some(false),
        color: Some([1.0, 0.0, 0.0]),
        intensity: None,
        range: Some(4.0),
    };
    let camera = CameraChange {
        fov: Some(179.0),
        focus: Some(3.0),
        stop: None,
    };
    let effect = EffectChange {
        amount: Some(3.0),
        opacity: Some(1.0),
        ..EffectChange::default()
    };
    let tint = Coloring {
        color: Some([0.5, 1.0, 1.0]),
        ..Coloring::default()
    };
    let glow = Coloring {
        color: Some([2.0, 0.0, 0.0]),
        material: Some("barrel".to_owned()),
        seconds: 1.5,
    };
    let wear = |asset: Option<&str>, part: Option<&str>| Look::Material {
        asset: asset.map(str::to_owned),
        part: part.map(str::to_owned),
    };
    let value = |name: &str, numbers: Option<&[f32]>, part: Option<&str>, seconds| {
        Look::Parameter(MaterialChange {
            name: name.to_owned(),
            numbers: numbers.map(<[f32]>::to_vec),
            part: part.map(str::to_owned),
            seconds,
        })
    };
    let world = game.world();
    assert_eq!(
        world.looks,
        [
            (1, Look::Visible(false), true),
            (1, Look::Light(Some(light)), true),
            (1, Look::Light(None), true),
            (1, Look::Camera(Some(camera)), true),
            (1, Look::Camera(None), true),
            (1, Look::Tint(tint), true),
            (1, Look::Effect(Some((Some(true), effect))), true),
            (1, Look::Glow(Coloring::default()), true),
            (1, Look::Glow(glow), true),
            (1, wear(Some("rust"), Some("barrel")), true),
            (1, wear(Some(""), None), true),
            (1, wear(None, None), true),
            (1, value("amount", Some(&[1.0]), None, 2.0), true),
            (
                1,
                value("paint", Some(&[1.0, 0.0, 0.0]), Some("barrel"), 0.0),
                true,
            ),
            (
                1,
                value("paint", Some(&[1.0, 0.0, 0.0, 0.5]), None, 0.0),
                true
            ),
            (1, value("paint", None, None, 0.0), true),
            (1, Look::Visible(true), false),
        ]
    );
    let size = EffectChange {
        size: Some(2.0),
        ..EffectChange::default()
    };
    assert_eq!(world.effect_changes, [(7, size, true)]);
    for (code, message) in [
        ("effects.change(7, {})", "say what to change: amount, size"),
        (
            "entity:set_light({ colour = 1 })",
            "there is no option `colour`",
        ),
        ("entity:set_tint(vector.create(0/0, 0, 0))", "tint"),
        (
            "entity:set_tint(nil, { part = 'barrel' })",
            "there is no option `part`",
        ),
        ("entity:set_glow(nil, { seconds = 0/0 })", "seconds"),
        (
            "entity:set_material_value('rust', 'much')",
            "`rust` has to be a number, a vector or a list",
        ),
        (
            "entity:set_material_value('rust', { 1, 2, 3, 4, 5 })",
            "`rust` has to be a number, a vector or a list",
        ),
        ("entity:set_material_value('rust', 0/0)", "`rust` must be"),
        (
            "entity:set_material('gold')",
            "the level has no material `gold`",
        ),
        (
            "entity:set_material('rust', { material = 'a' })",
            "there is no option `material`",
        ),
    ] {
        let mut game = single(&format!("function start() {code} end"));
        steps(&mut game, 1);
        let fault = fault(&mut game);
        assert!(fault.message.contains(message), "{fault}");
    }
}

#[test]
fn tags_come_and_go() {
    let code = r#"
function start()
    print(entity:has_tag("ill"), #world.find_all("ill"))
    entity:add_tag("ill")
    entity:add_tag("ill")
    print(entity:has_tag("ill"), #world.find_all("ill"))
    entity:remove_tag("ill")
    entity:remove_tag("never.had")
    print(entity:has_tag("ill"), #world.find_all("ill"))
end"#;
    let mut game = build().script("a", code).entity(1, "a").start();
    steps(&mut game, 1);
    no_faults(&mut game);
    assert_eq!(printed(&game), ["false 0", "true 1", "false 0"]);
    for (code, message) in [
        (
            "function start() entity:add_tag('two words') end",
            "a tag has 1 to 64 letters",
        ),
        (
            "function start() entity:remove_tag('') end",
            "a tag has 1 to 64 letters",
        ),
        (
            "function frame_update() entity:add_tag('ill') end",
            "entity:add_tag",
        ),
    ] {
        let mut game = single(code);
        steps(&mut game, 1);
        let fault = fault(&mut game);
        assert!(fault.message.contains(message), "{fault}");
    }
}

#[test]
fn mistakes_in_names_are_reported() {
    let mut game = single("function on_colision() end\nfunction update() end\nstart = 5");
    steps(&mut game, 1);
    let warnings = warnings(&game).join("\n");
    for name in ["`on_colision`", "`update`", "`start` is a number"] {
        assert!(warnings.contains(name), "{warnings}");
    }
    for (code, message) in [
        ("entity.colour = 1", "`colour` of an entity cannot be set"),
        ("print(entity.colour)", "an entity has no `colour`"),
        (
            "audio.play('ding', { volum = 1 })",
            "there is no option `volum`",
        ),
        ("audio.play('ding')", "the level has no sound `ding`"),
        (
            "effects.play('dust', { on = entity })",
            "the level has no effect `dust`",
        ),
        ("effects.play('dust')", "say where with `at`"),
        (
            "effects.play('dust', { at = vector.zero, direction = vector.zero })",
            "the direction must not be zero",
        ),
        ("input.down('jmup')", "there is no input action `jmup`"),
        ("game.load_level('nowhere')", "there is no level `nowhere`"),
        (
            "world.spawn('nothing', vector.zero)",
            "there is no prefab `nothing`",
        ),
        (
            "entity.position = vector.create(0/0, 0, 0)",
            "position must be made of finite numbers",
        ),
        ("entity.position = 5", "vector"),
        (
            "entity.velocity = vector.one",
            "it needs a dynamic, kinematic or character collider",
        ),
        ("parameters({})", "belongs at the top of the script"),
        ("task.wait(1)", "task.wait only works inside"),
    ] {
        let mut game = single(&format!("function start()\n{code}\nend"));
        steps(&mut game, 1);
        let fault = fault(&mut game);
        assert!(fault.message.contains(message), "{code}: {fault}");
        assert_eq!(
            (fault.file.as_str(), fault.line),
            ("a.luau", Some(2)),
            "{code}: {fault:?}"
        );
    }
}

#[test]
fn frames_and_loading_cannot_change_the_game() {
    for code in [
        "world.spawn('x', vector.zero)",
        "entity:destroy()",
        "entity:set('a', 1)",
        "entity:send('a')",
        "world.broadcast('a')",
        "entity.velocity = vector.zero",
        "save.set('a', 1)",
        "game.win()",
        "task.delay(1, print)",
    ] {
        for (source, message) in [
            (
                format!("function frame_update() {code} end"),
                "works in fixed steps only",
            ),
            (code.to_owned(), "does not work while the script loads"),
        ] {
            let mut game = single(&source);
            steps(&mut game, 1);
            let fault = fault(&mut game);
            assert!(fault.message.contains(message), "{source}: {fault}");
        }
    }
}

#[test]
fn input_screen_and_saved_values_reach_the_host() {
    let mut game = single(
        r#"
        function fixed_update()
            if input.pressed("jump") then print("pressed", input.value("jump")) end
            if input.released("jump") then print("released") end
        end
        function start()
            save.set("best", { time = 1.5, who = "me" })
            print(save.get("best").time, save.get("none", 7), save.get("none"))
            ui.text("score", "10", { x = 0.5, color = vector.create(1, 0, 0) })
            ui.menu("pause", "Pause", { "Continue", "Quit" })
        end
        function on_event(name, data) print(name, data.menu, data.choice) ui.close_menu(data.menu) end
        "#,
    );
    steps(&mut game, 1);
    game.set_action("jump", 1.0);
    steps(&mut game, 2);
    game.set_action("jump", 0.0);
    game.choose("pause", 2).unwrap();
    assert!(game.choose("pause", 3).is_err());
    steps(&mut game, 1);
    no_faults(&mut game);
    assert_eq!(
        printed(&game),
        ["1.5 7 nil", "pressed 1", "menu pause 2", "released"]
    );
    let text = &game.world().texts["score"];
    assert_eq!((text.x, text.color), (0.5, [1.0, 0.0, 0.0, 1.0]));
    assert!(game.world().menus.is_empty());
}

#[test]
fn rays_and_directions_agree() {
    let wall = Components {
        collider: Some(cube(Body::Static)),
        ..Components::default()
    };
    let mut game = build()
        .script(
            "a",
            r#"
            function start()
                entity:look_at(vector.create(5, 0, 0))
                print(vector.floor(entity.forward + vector.one * 0.5))
                local hit = world.raycast(entity.position, entity.forward, 10, entity)
                print(hit.entity.name, math.round(hit.distance * 10), hit.normal.x)
                print(world.raycast(entity.position, entity.forward, 4))
                entity.rotation = vector.create(0, 90, 0)
                print(math.round(entity.rotation.y), math.round(entity.forward.x))
            end"#,
        )
        .entity(1, "a")
        .with(2, wall, [5.0, 0.0, 0.0])
        .start();
    steps(&mut game, 1);
    no_faults(&mut game);
    assert_eq!(printed(&game), ["1, 0, 0", "E2 45 -1", "nil", "90 -1"]);
}

#[test]
fn the_game_can_destroy_an_entity_with_its_children() {
    let part = r#"
        function fixed_update() print("alive", entity.name) end
        function on_destroy() print("end", entity.name, entity.position) end
    "#;
    let mut game = build()
        .script("part", part)
        .script(
            "maker",
            "function start() world.spawn('box', vector.one) end",
        )
        .prefab("box", vec![script("part"), script("part")])
        .entity(1, "maker")
        .start();
    steps(&mut game, 2);
    game.scripts_mut().destroy(1 << 50);
    steps(&mut game, 2);
    no_faults(&mut game);
    let expected = [
        "alive box 1",
        "alive box 2",
        "end box 1 1, 1, 1",
        "end box 2 1, 1, 1",
    ];
    assert_eq!(printed(&game), expected);
    assert!(game.scripts().state(1 << 50).is_none());
}

#[test]
fn a_script_that_was_put_away_goes_on_where_it_was() {
    let source = r#"
        local state = persist({ visits = 0 })
        function start() print("start", state.visits) end
        function on_return() print("back", state.visits) end
        function fixed_update()
            state.visits += 1
            task.delay(0, print, "never", state.visits)
            print("random", math.random(1000000))
        end
    "#;
    let run = |away: bool| {
        let mut game = build()
            .script("a", source)
            .script("b", "function start() print('anew') end")
            .entity(1, "a")
            .entity(2, "b")
            .start();
        steps(&mut game, 1);
        if away {
            let binding = |name: &str| ScriptBinding {
                script: format!("{name}.luau"),
                ..ScriptBinding::default()
            };
            let scripts = game.scripts_mut();
            let mut kept = scripts.put_away(&[1, 2]);
            assert_eq!(kept.keys().copied().collect::<Vec<_>>(), [1]);
            assert!(!scripts.is_running(1));
            let kept = kept.remove(&1).unwrap();
            scripts.bring_back(1, binding("a"), kept.clone());
            // Away again before it ran, nothing is lost.
            assert_eq!(scripts.put_away(&[1])[&1].state, kept.state);
            scripts.bring_back(1, binding("a"), kept);
            scripts.attach(2, binding("b"));
        }
        steps(&mut game, 1);
        no_faults(&mut game);
        let lines = printed(&game).into_iter().map(str::to_owned);
        lines.collect::<Vec<_>>()
    };
    let lines = run(true);
    let words: Vec<_> = lines.iter().map(|l| l.split(' ').next().unwrap()).collect();
    assert_eq!(words, ["start", "anew", "random", "back", "anew", "random"]);
    assert_eq!(lines[3], "back 1");
    assert_ne!(lines[2], lines[5], "the numbers do not start over");
    assert_eq!(run(true), lines);
    assert!(run(false).contains(&"never 1".to_owned()));
}

#[test]
fn a_world_without_parts_is_always_loaded() {
    let mut game = single(
        r#"
        function start()
            world.load_around("here", entity, 50)
            world.load_around("here", nil)
            entity:keep_loaded(true)
            print(entity.valid, entity.asleep, world.is_loaded(vector.zero, 10))
            print(pcall(world.layer, "night"))
            print(pcall(world.load_around, "x", "a name"))
        end
        "#,
    );
    steps(&mut game, 1);
    no_faults(&mut game);
    let lines = printed(&game);
    assert_eq!(lines[0], "true false true");
    assert!(lines[1].contains("no layer `night`"), "{}", lines[1]);
    assert!(lines[2].contains("not a string"), "{}", lines[2]);
}

#[test]
fn scripts_tell_senses_and_minds() {
    let code = r#"
function start()
    local other = world.find("E2")
    entity:make_noise(12)
    world.noise(vector.create(0, 5, 0), 3)
    world.noise(vector.create(1, 5, 0), 4, { by = other })
    entity:notice(other)
    local sensed = entity:sensed()
    print(#sensed, sensed[1].entity == other, sensed[1].seen, sensed[1].at, sensed[1].ago)
    entity:use_mind("guard")
    print(table.concat(entity:doing(), ", "))
    entity:use_mind()
    print(#entity:doing(), #other:sensed())
end"#;
    let start = |code: &str| {
        let mut game = build().script("a", code).entity(1, "a");
        game = game.entity(2, "b").script("b", "");
        let mut game = game.start();
        steps(&mut game, 1);
        game
    };
    let mut game = start(code);
    no_faults(&mut game);
    assert_eq!(printed(&game), ["1 true true 0, 0, 0 0", "guard", "0 0"]);
    let noises = [
        (Vec3::ZERO, 12.0, Some(1)),
        (Vec3::new(0.0, 5.0, 0.0), 3.0, None),
        (Vec3::new(1.0, 5.0, 0.0), 4.0, Some(2)),
    ];
    assert_eq!(game.world().noises, noises);
    for (call, problem) in [
        ("entity:make_noise(-1)", "0 to 10000 metres"),
        ("world.noise(vector.zero, 1, { from = 2 })", "from"),
    ] {
        let fault = fault(&mut start(&format!("function start() {call} end")));
        assert!(fault.message.contains(problem), "{call}: {fault}");
    }
}

#[test]
fn a_mind_runs_functions_and_hears_how_they_ended() {
    let code = r#"
function quick(with) print("quick", with) end
function no() return false end
function slow(with)
    print("begins")
    task.wait(0.05)
    print("ends", with)
    return with
end
function broken() task.wait(0) error("oh") end
local secret = function() end
number = 3
"#;
    let mut game = build().script("a", code).entity(1, "a").start();
    let (scripts, world) = game.parts();
    // It has not been loaded yet.
    assert_eq!(scripts.begin_task(world, 1, "quick", None), None);
    let dt = 1.0 / 60.0;
    scripts.fixed_update(world, dt, &[]);
    let number = ScriptValue::Number(5.0);
    let mut begin = |world: &mut game_script::headless::World, name: &str, with| {
        scripts.begin_task(world, 1, name, with)
    };
    assert_eq!(
        begin(world, "quick", Some(&number)),
        Some(TaskState::Over(true))
    );
    assert_eq!(begin(world, "no", None), Some(TaskState::Over(false)));
    for none in ["nothing", "secret", "number"] {
        assert_eq!(begin(world, none, None), None, "{none}");
    }
    let no = ScriptValue::Bool(false);
    let mut slow =
        |world: &mut game_script::headless::World, with| match begin(world, "slow", Some(with)) {
            Some(TaskState::Running(id)) => id,
            other => panic!("{other:?}"),
        };
    let ids = [slow(world, &number), slow(world, &no), slow(world, &number)];
    scripts.end_task(1, ids[2]);
    let waits = [TaskState::Running(ids[0]), TaskState::Running(ids[1])];
    assert_eq!([ids[0], ids[1]].map(|id| scripts.task_state(id)), waits);
    for _ in 0..4 {
        scripts.fixed_update(world, dt, &[]);
    }
    let ends = [TaskState::Over(true), TaskState::Over(false)];
    assert_eq!([ids[0], ids[1]].map(|id| scripts.task_state(id)), ends);
    // A script that stops takes its tasks along.
    let Some(TaskState::Running(id)) = scripts.begin_task(world, 1, "broken", None) else {
        panic!("it waits");
    };
    scripts.fixed_update(world, dt, &[]);
    assert_eq!(scripts.task_state(id), TaskState::Over(false));
    assert_eq!(scripts.take_faults().len(), 1);
    assert_eq!(scripts.begin_task(world, 1, "quick", None), None);
    assert_eq!(
        printed(&game),
        [
            "quick 5",
            "begins",
            "begins",
            "begins",
            "ends 5",
            "ends false"
        ]
    );
}

#[test]
fn scripts_find_plants_and_take_them_away() {
    let code = r#"
function start()
    local near = plants.near(vector.zero, 6)
    assert(#near == 2 and near[1].kind == "Bush" and near[2].kind == "Pine")
    local pine = plants.near(vector.zero, 6, "Pine")[1]
    assert(pine.at == vector.create(5, 1, 0) and pine.size == 1.5 and pine.turn == 90)
    assert(#plants.clear(pine.at, 0.1, pine.kind) == 1)
    assert(#plants.near(vector.zero, 6) == 1)
end
function frame_update()
    assert(not pcall(plants.clear, vector.zero, 6))
end"#;
    let mut game = build().script("a", code).entity(1, "a").start();
    let plant = |kind: &str, x: f32| PlantFound {
        kind: kind.to_owned(),
        at: Vec3::new(x, 1.0, 0.0),
        size: 1.5,
        turn: std::f32::consts::FRAC_PI_2,
    };
    game.parts().1.plants = vec![plant("Pine", 5.0), plant("Pine", 9.0), plant("Bush", 2.0)];
    steps(&mut game, 1);
    no_faults(&mut game);
    let left: Vec<_> = game.world().plants.iter().map(|plant| plant.at.x).collect();
    assert_eq!(left, [9.0, 2.0]);
}
