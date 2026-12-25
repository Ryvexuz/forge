//! Trees of minds, with a body that writes down what it is told.

use std::collections::BTreeMap;
use std::sync::Arc;

use foundation::vec::Vec3;
use minds::{Body, Does, Measure, Mind, MindDef, Plan, Status, Value};

const STEP: f32 = 1.0 / 60.0;

/// Tasks named `yes` and `no` are over at once, `long` after `length` steps, and all others go on.
#[derive(Default)]
struct Doll {
    keys: BTreeMap<String, Value>,
    revision: u64,
    length: u32,
    left: BTreeMap<usize, u32>,
    said: Vec<String>,
}

impl Doll {
    fn set(&mut self, key: &str, value: impl Into<Option<Value>>) {
        match value.into() {
            Some(value) => self.keys.insert(key.into(), value),
            None => self.keys.remove(key),
        };
        self.revision += 1;
    }

    fn take(&mut self) -> String {
        std::mem::take(&mut self.said).join(" ")
    }
}

fn name(does: &Does) -> String {
    match does {
        Does::Task { task, .. } => task.clone(),
        other => other.word().to_owned(),
    }
}

impl Body for Doll {
    fn revision(&self) -> u64 {
        self.revision
    }
    fn measure(&mut self, of: &Measure) -> Option<Value> {
        match of {
            Measure::Key(key) => self.keys.get(key).cloned(),
            // As far as it says, without anybody being told of a change.
            Measure::Distance(key) => self.keys.get(&format!("{key}_far")).cloned(),
            _ => None,
        }
    }
    fn remember(&mut self, key: &str, value: Option<Value>) {
        self.set(key, value);
    }
    fn begin(&mut self, node: usize, does: &Does) -> Status {
        let name = name(does);
        self.said.push(name.clone());
        match name.as_str() {
            "yes" => Status::Over(true),
            "no" => Status::Over(false),
            "long" => {
                self.left.insert(node, self.length);
                Status::Running
            }
            _ => Status::Running,
        }
    }
    fn go_on(&mut self, node: usize, does: &Does) -> Status {
        assert!(!matches!(name(does).as_str(), "yes" | "no"), "it was over");
        let Some(left) = self.left.get_mut(&node) else {
            return Status::Running;
        };
        *left -= 1;
        if *left > 0 {
            return Status::Running;
        }
        self.left.remove(&node);
        Status::Over(true)
    }
    fn stop(&mut self, _: usize, does: &Does) {
        self.said.push(format!("-{}", name(does)));
    }
    fn serve(&mut self, task: &str) {
        self.said.push(format!("+{task}"));
    }
}

/// Tasks are written as `!name`, for short.
fn def(root: &str) -> MindDef {
    let mut text = String::new();
    let mut parts = root.split('!');
    text += parts.next().unwrap();
    for part in parts {
        let end = part
            .find(|c: char| !c.is_alphanumeric())
            .unwrap_or(part.len());
        text += &format!(r#""do":"task","task":"{}"{}"#, &part[..end], &part[end..]);
    }
    let text = format!(r#"{{"format":"mind","version":1,"root":{text}}}"#);
    MindDef::from_json(&text).unwrap_or_else(|e| panic!("{e}\n{text}"))
}

fn mind(root: &str) -> Mind {
    let plan = Plan::new("a", &def(root), |_, _| panic!("no other files")).unwrap();
    Mind::new(Arc::new(plan), 7)
}

fn go(mind: &mut Mind, doll: &mut Doll, steps: u32) -> String {
    for _ in 0..steps {
        mind.step(STEP, doll);
    }
    doll.take()
}

#[test]
fn the_first_that_can_goes_on_until_a_better_one_can() {
    let mut mind = mind(
        r#"{"do":"first","children":[
            {!flee,"when":["health < 20"]},
            {"do":"all","when":["target"],"children":[{!yes},{!bite}]},
            {!walk}
        ]}"#,
    );
    let mut doll = Doll::default();
    assert_eq!(go(&mut mind, &mut doll, 30), "walk");
    assert_eq!(mind.doing(), ["Task walk"]);
    doll.set("target", Value::Entity(3));
    assert_eq!(go(&mut mind, &mut doll, 1), "-walk yes bite");
    doll.set("health", Value::Number(50.0));
    assert_eq!(go(&mut mind, &mut doll, 30), "");
    doll.set("health", Value::Number(10.0));
    assert_eq!(go(&mut mind, &mut doll, 1), "-bite flee");
    // Not hurt any more, so it goes back to what comes next.
    doll.set("health", Value::Number(60.0));
    assert_eq!(go(&mut mind, &mut doll, 1), "-flee yes bite");
    doll.set("target", None);
    assert_eq!(go(&mut mind, &mut doll, 1), "-bite walk");
    let shown = |node| mind.shown(node).unwrap();
    assert!(shown(0).running && shown(5).running && !shown(1).running);
    assert_eq!(shown(3).last, Some(true));
    mind.stop(&mut doll);
    assert_eq!(doll.take(), "-walk");
    assert!(mind.doing().is_empty());
}

#[test]
fn distances_are_looked_at_although_nobody_tells() {
    let mut mind =
        mind(r#"{"do":"first","children":[{!bite,"when":["distance target < 2"]},{!walk}]}"#);
    let mut doll = Doll::default();
    let far = |doll: &mut Doll, far| {
        doll.keys.insert("target_far".into(), Value::Number(far));
    };
    far(&mut doll, 5.0);
    assert_eq!(go(&mut mind, &mut doll, 20), "walk");
    far(&mut doll, 1.0);
    assert_eq!(go(&mut mind, &mut doll, 8), "-walk bite");
    far(&mut doll, 5.0);
    assert_eq!(go(&mut mind, &mut doll, 8), "-bite walk");
}

#[test]
fn what_failed_is_not_tried_again_and_again() {
    // `no` could begin all the time. It gets its turn when everything begins anew.
    let mut mind1 = mind(r#"{"do":"first","children":[{!no},{!walk}]}"#);
    let mut doll = Doll::default();
    assert_eq!(go(&mut mind1, &mut doll, 100), "no walk");
    // With a cooldown it gets another turn after that.
    let mut mind2 = mind(r#"{"do":"first","children":[{!no,"cooldown":1},{!walk}]}"#);
    assert_eq!(go(&mut mind2, &mut doll, 50), "no walk");
    assert_eq!(go(&mut mind2, &mut doll, 20), "-walk no walk");
}

#[test]
fn once_begun_it_can_go_on_to_its_end() {
    let mut mind =
        mind(r#"{"do":"first","children":[{!long,"when":["target"],"keep":true},{!walk}]}"#);
    let mut doll = Doll {
        length: 30,
        ..Doll::default()
    };
    doll.set("target", Value::Bool(true));
    assert_eq!(go(&mut mind, &mut doll, 10), "long");
    doll.set("target", None);
    assert_eq!(go(&mut mind, &mut doll, 10), "");
    assert_eq!(go(&mut mind, &mut doll, 20), "walk");
}

#[test]
fn times_limits_and_repetitions() {
    let mut doll = Doll {
        length: 3,
        ..Doll::default()
    };
    let mut three = mind(r#"{"do":"all","children":[{!long,"again":3},{!walk}]}"#);
    assert_eq!(go(&mut three, &mut doll, 30), "long long long walk");
    let mut waits = mind(r#"{"do":"all","children":[{"do":"wait","seconds":0.5},{!walk}]}"#);
    assert_eq!(go(&mut waits, &mut doll, 29), "");
    assert_eq!(go(&mut waits, &mut doll, 3), "walk");
    let mut limited = mind(r#"{"do":"first","children":[{!bite,"limit":0.5},{!walk}]}"#);
    assert_eq!(go(&mut limited, &mut doll, 29), "bite");
    assert_eq!(go(&mut limited, &mut doll, 3), "-bite walk");
    let mut always = mind(r#"{!no,"again":"always"}"#);
    assert_eq!(go(&mut always, &mut doll, 4), "no no no no");
    let mut until = mind(
        r#"{"do":"all","children":[{!no,"again":"until it fails"},
            {!no,"counts":"inverted"},{!no,"counts":"success"},{!yes,"counts":"failure"},{!walk}]}"#,
    );
    assert_eq!(go(&mut until, &mut doll, 1), "no no no yes");
    // Everything failed, so it is quiet for a moment.
    assert_eq!(go(&mut until, &mut doll, 4), "");
    assert_eq!(go(&mut until, &mut doll, 4), "no no no yes");
}

#[test]
fn several_at_the_same_time_end_together() {
    let mut doll = Doll {
        length: 5,
        ..Doll::default()
    };
    let tree = |until: &str| {
        format!(
            r#"{{"do":"all","children":[{{"do":"together","until":"{until}","children":[
                {{!long}},{{!aim}},{{!yes}}]}},{{!walk}}]}}"#
        )
    };
    let mut any = mind(&tree("any"));
    assert_eq!(go(&mut any, &mut doll, 20), "long aim yes -long -aim walk");
    let mut all = mind(&tree("all"));
    assert_eq!(go(&mut all, &mut doll, 20), "long aim yes");
    // Those beside the main one begin again and again.
    let mut main = mind(&tree("main"));
    assert_eq!(
        go(&mut main, &mut doll, 20),
        "long aim yes yes yes yes yes -aim walk"
    );
    let mut fails =
        mind(r#"{"do":"first","children":[{"do":"together","children":[{!aim},{!no}]},{!walk}]}"#);
    assert_eq!(go(&mut fails, &mut doll, 20), "aim no -aim walk");
}

#[test]
fn chance_is_fair_and_the_best_one_wins() {
    let mut doll = Doll::default();
    let mut dice = mind(
        r#"{"do":"random","weights":[3,1,0],"again":"always","children":[
            {!yes,"during":[{"task":"a"}]},{!yes,"during":[{"task":"b"}]},{!no}]}"#,
    );
    let said = go(&mut dice, &mut doll, 4000);
    let count = |what: &str| said.split(' ').filter(|word| *word == what).count();
    assert_eq!((count("+a") + count("+b"), count("no")), (4000, 0));
    assert!((2800..3200).contains(&count("+a")), "{}", count("+a"));
    let mut rare = mind(
        r#"{"do":"first","again":"always","children":[{!yes,"chance":0.1},{!yes,"during":[{"task":"b"}]}]}"#,
    );
    let said = go(&mut rare, &mut doll, 4000);
    let often = 4000 - said.split(' ').filter(|word| *word == "+b").count();
    assert!((300..500).contains(&often), "{often}");

    let mut best = mind(
        r#"{"do":"best","loyal":0.1,"children":[{!eat},{!sleep},{!play}],"scores":[
            [{"of":"hunger","to":100}],
            [{"of":"tired","to":100},{"of":"distance bed","from":50,"to":0}],
            [{"of":"bored","to":100}]]}"#,
    );
    let number = |doll: &mut Doll, key: &str, value| doll.set(key, Value::Number(value));
    number(&mut doll, "hunger", 50.0);
    number(&mut doll, "bored", 40.0);
    assert_eq!(go(&mut best, &mut doll, 2), "eat");
    // A little better is not enough.
    number(&mut doll, "bored", 55.0);
    assert_eq!(go(&mut best, &mut doll, 20), "");
    number(&mut doll, "bored", 65.0);
    assert_eq!(go(&mut best, &mut doll, 1), "-eat play");
    // Tired, but the bed is far away. Both count.
    number(&mut doll, "tired", 100.0);
    number(&mut doll, "bed_far", 45.0);
    assert_eq!(go(&mut best, &mut doll, 10), "");
    number(&mut doll, "bed_far", 5.0);
    assert_eq!(go(&mut best, &mut doll, 10), "-play sleep");
}

#[test]
fn services_run_beside_what_goes_on() {
    let mut mind = mind(
        r#"{"do":"all","children":[{"do":"set","key":"mode","value":"calm"},
            {!walk,"when":["mode = \"calm\""],"during":[{"task":"look","every":0.5}]}]}"#,
    );
    let mut doll = Doll::default();
    assert_eq!(go(&mut mind, &mut doll, 59), "+look walk +look");
    assert_eq!(doll.keys["mode"], Value::Text("calm".into()));
    doll.set("mode", None);
    assert_eq!(go(&mut mind, &mut doll, 2), "-walk");
}

#[test]
fn minds_go_on_in_other_files() {
    let outer = def(
        r#"{"do":"first","children":[{"do":"mind","file":"fight.bsmind","when":["target"]},{!walk}]}"#,
    );
    assert_eq!(outer.files(), ["fight.bsmind"]);
    let inner = def(r#"{"do":"all","children":[{!yes},{!bite}]}"#);
    let load = |from: &str, file: &str| {
        assert_eq!((from, file), ("minds/guard.bsmind", "fight.bsmind"));
        Ok(("minds/fight.bsmind".to_owned(), inner.clone()))
    };
    let plan = Plan::new("minds/guard.bsmind", &outer, load).unwrap();
    assert_eq!(plan.len(), 6);
    assert_eq!(plan.origin(4), Some(("minds/fight.bsmind", 2)));
    assert_eq!(plan.origin(5), Some(("minds/guard.bsmind", 2)));
    let mut mind = Mind::new(Arc::new(plan), 1);
    let mut doll = Doll::default();
    assert_eq!(go(&mut mind, &mut doll, 5), "walk");
    doll.set("target", Value::Bool(true));
    assert_eq!(go(&mut mind, &mut doll, 5), "-walk yes bite");
    let round = |_: &str, _: &str| Ok(("a".to_owned(), outer.clone()));
    assert!(
        Plan::new("a", &outer, round)
            .unwrap_err()
            .contains("in itself")
    );
}

#[test]
fn a_file_keeps_everything() {
    let text = r#"{"do":"first","name":"Guard","children":[
        {"do":"all","when":["target","distance target < 10"],"keep":true,"chance":0.5,"cooldown":2,
         "limit":3,"again":"always","counts":"success","during":[{"task":"look","every":0.25}],
         "children":[{"do":"go","to":"target","near":2,"speed":3},{"do":"go","to":[1,2.5,3]},
            {"do":"face","to":"target","within":10,"speed":90},{"do":"wait","seconds":2,"spread":1}]},
        {"do":"random","weights":[1,2],"children":[{"do":"sound","sound":"growl"},{"do":"nothing"}]},
        {"do":"best","loyal":0.2,"scores":[[{"of":"distance target","from":10,"to":0,"shape":"soft"}]],
         "children":[{"do":"play","clip":"bite","blend":0.1}]},
        {"do":"together","until":"main","children":[{"do":"animate","parameter":"aim","value":true},
            {"do":"set","key":"mode","value":"angry"},{"do":"set","key":"mode"},
            {"do":"tell","event":"hit","value":5,"to":"target"},{"do":"task","task":"strike","with":[0,1,0]},
            {"do":"mind","file":"other.bsmind"}]},
        {"do":"find","key":"cover","around":"target","within":[2,12],"hidden_from":"target",
         "near":"target","apart":1.5,"tries":40}
    ]}"#;
    let whole = def(text);
    let again = MindDef::from_json(&whole.to_json().unwrap()).unwrap();
    assert_eq!(again, whole);
    for word in Does::WORDS {
        assert_eq!(Does::usual(word).unwrap().word(), word);
        assert!(
            whole
                .to_json()
                .unwrap()
                .contains(&format!("\"do\": \"{word}\"")),
            "{word}"
        );
    }
    let Does::Go { to, .. } = &whole.root.children()[0].children()[1].does else {
        panic!("it goes");
    };
    assert_eq!(*to, minds::Goal::Point(Vec3::new(1.0, 2.5, 3.0)));

    for (node, wrong) in [
        (r#"{"do":"dance"}"#, "root.do`: `dance` is none of first"),
        (r#"{"do":"go"}"#, "to` is missing"),
        (r#"{"do":"go","to":"a b"}"#, "to`"),
        (r#"{"do":"wait","second":1}"#, "second`"),
        (r#"{"do":"wait","seconds":-1}"#, "seconds`"),
        (r#"{"do":"nothing","when":["health <"]}"#, "`health <`"),
        (r#"{"do":"nothing","again":0}"#, "`root.again`"),
        (r#"{"do":"best","children":[{"do":"nothing"}]}"#, "scores`"),
        (
            r#"{"do":"first","children":[{"do":"sound","sound":""}]}"#,
            "sound`",
        ),
        (r#"{"do":"find","key":"cover","within":[5,2]}"#, "within`"),
    ] {
        let text = format!(r#"{{"format":"mind","version":1,"root":{node}}}"#);
        let error = MindDef::from_json(&text).unwrap_err();
        assert!(error.contains(wrong), "{node}: {error}");
    }
}
