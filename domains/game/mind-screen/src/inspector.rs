//! The values of the chosen node.

use asset_db::catalog::{relative_uri, resolve_uri};
use live_link::level_document::AssetKind;
use minds::{Again, Does, Goal, Join, Measure, NodeDef, Score, Service, Shape, Test, Turns, Value};
use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid, Rows};
use studio_ui::units::Unit;
use studio_ui::{Icon, Palette, RichText, ScrollArea, Ui};

use crate::Available;
use crate::document::Document;
use crate::words::GROUPS;

const DAY: f64 = 86_400.0;

fn seconds() -> NumberSpec {
    let spec = NumberSpec::default().range(0.0, DAY).decimals(0, 2);
    spec.unit(Unit::TIME)
}

fn metres() -> NumberSpec {
    let spec = NumberSpec::default().range(0.0, 1000.0).decimals(0, 2);
    spec.unit(Unit::LENGTH)
}

fn degrees(least: f64, most: f64) -> NumberSpec {
    let spec = NumberSpec::default().range(least, most).decimals(0, 1);
    spec.unit(Unit::DEGREES)
}

/// The shortest number that is the same `f32`.
fn tidy(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(f64::from(value))
}

fn note(rows: &mut Rows<'_, '_>, text: &str) {
    let ui = rows.ui();
    let weak = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(weak));
}

/// Two of the same kind have another number, so that each row is one of its own.
fn numbered(name: &str, at: usize) -> String {
    match at {
        0 => name.to_owned(),
        at => format!("{name} {}", at + 1),
    }
}

struct Work<'a> {
    document: &'a mut Document,
    available: Available<'a>,
    id: u32,
}

type Result<T = ()> = std::result::Result<T, String>;

impl Work<'_> {
    /// Changes the node that is shown.
    fn set(&mut self, label: &str, with: impl FnOnce(&mut NodeDef) -> Result) {
        let id = self.id;
        self.document.edit(label, |mind| {
            with(mind.get_mut(id).ok_or("the node is gone")?)
        });
    }

    fn number(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        spec: NumberSpec,
        usual: f32,
        now: f32,
        set: impl FnOnce(&mut NodeDef, f32),
    ) {
        let id = self.id;
        let usual = Some(tidy(usual));
        self.document
            .number(rows, name, spec, usual, tidy(now), |mind, to| {
                if let Some(node) = mind.get_mut(id) {
                    set(node, to as f32);
                }
            });
    }

    /// Text that has to be there.
    fn text(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: &str,
        set: impl FnOnce(&mut NodeDef, String) -> Result,
    ) {
        let id = self.id;
        self.document.whole_text(rows, name, now, |mind, to| {
            let node = mind.get_mut(id).ok_or("the node is gone")?;
            set(node, to.trim().to_owned())
        });
    }

    /// The same, picked from what there is if that is known.
    fn picked(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        all: &[String],
        now: &str,
        set: impl FnOnce(&mut NodeDef, String) -> Result,
    ) {
        if all.is_empty() {
            return self.text(rows, name, now, set);
        }
        let mut all: Vec<&str> = all.iter().map(String::as_str).collect();
        if !all.contains(&now) {
            all.insert(0, now);
        }
        let at = all.iter().position(|one| *one == now);
        let id = self.id;
        self.document.choice(rows, name, &all, at, |mind, at| {
            let node = mind.get_mut(id).ok_or("the node is gone")?;
            set(node, all[at].to_owned())
        });
    }

    /// Text that may be missing.
    fn maybe(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: Option<String>,
        set: impl FnOnce(&mut NodeDef, Option<String>) -> Result,
    ) {
        let now = now.unwrap_or_default();
        self.text(rows, name, &now, |node, to| {
            set(node, Some(to).filter(|to| !to.is_empty()))
        });
    }

    fn value(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: Option<&Value>,
        get: fn(&mut Does) -> Option<&mut Option<Value>>,
    ) {
        self.maybe(rows, name, now.map(Value::to_string), |node, to| {
            *get(&mut node.does).ok_or("it does something else now")? =
                to.map(|text| Value::parse(&text));
            Ok(())
        });
    }

    fn goal(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: &Goal,
        get: fn(&mut Does) -> Option<&mut Goal>,
    ) {
        self.text(rows, name, &now.to_string(), |node, to| {
            *get(&mut node.does).ok_or("it does something else now")? = Goal::parse(&to)?;
            Ok(())
        });
    }

    fn words<T: Copy + PartialEq>(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        all: &[(&str, T)],
        now: T,
        set: impl FnOnce(&mut NodeDef, T),
    ) {
        let names: Vec<&str> = all.iter().map(|(name, _)| *name).collect();
        let at = all.iter().position(|(_, one)| *one == now);
        let id = self.id;
        self.document.choice(rows, name, &names, at, |mind, at| {
            set(mind.get_mut(id).ok_or("the node is gone")?, all[at].1);
            Ok(())
        });
    }
}

/// How a list of something is changed as text.
struct Lines<T> {
    /// Of one, and of the button for another one.
    names: [&'static str; 2],
    shown: fn(&T) -> String,
    /// Takes over the rest from the one that was there.
    read: fn(&T, &str) -> Result<T>,
    get: fn(&mut NodeDef) -> &mut Vec<T>,
    new: T,
}

/// Changes one of a list, takes it away or adds another.
fn list<T: Clone>(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, all: &[T], lines: Lines<T>) {
    let Lines {
        names: [name, add],
        shown,
        read,
        get,
        new,
    } = lines;
    for (at, one) in all.iter().enumerate() {
        let mut text = shown(one);
        let (edit, gone) = rows.removable_text(&numbered(name, at), &mut text);
        if gone {
            work.set(&format!("Remove {name}"), |node| {
                let all = get(node);
                if at < all.len() {
                    all.remove(at);
                }
                Ok(())
            });
        } else if edit.committed && text != shown(one) {
            work.set(name, |node| {
                let to = read(one, &text)?;
                if let Some(one) = get(node).get_mut(at) {
                    *one = to;
                }
                Ok(())
            });
        }
    }
    if rows.ui().add(Button::new(add).icon(Icon::Plus)).clicked() {
        work.set(add, |node| {
            get(node).push(new);
            Ok(())
        });
    }
}

/// `false` if there is nothing to show.
pub fn show(
    ui: &mut Ui,
    document: &mut Document,
    available: Available<'_>,
    chosen: Option<u32>,
) -> bool {
    let Some(node) = chosen.and_then(|id| document.now().get(id)).cloned() else {
        return false;
    };
    let mut work = Work {
        id: node.id,
        document,
        available,
    };
    ScrollArea::vertical()
        .id_salt("mind properties")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Values that are still being typed belong to the node that was chosen before.
            ui.push_id(node.id, |ui| {
                PropertyGrid::new("Properties").show(ui, |rows| all(rows, &mut work, &node));
            });
        });
    true
}

fn all(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, node: &NodeDef) {
    rows.section("Does", |rows| {
        let kinds: Vec<(&str, &str)> = GROUPS
            .iter()
            .flat_map(|(_, kinds)| kinds.iter().map(|(word, name, _)| (*name, *word)))
            .collect();
        let names: Vec<&str> = kinds.iter().map(|(name, _)| *name).collect();
        let now = kinds.iter().position(|(_, word)| *word == node.does.word());
        let id = work.id;
        work.document.choice(rows, "Does", &names, now, |mind, at| {
            let new = crate::words::new_node(kinds[at].1).ok_or("unknown")?;
            let node = mind.get_mut(id).ok_or("the node is gone")?;
            node.turn_into(new.does)
        });
        work.maybe(
            rows,
            "Name",
            Some(node.name.clone()).filter(|name| !name.is_empty()),
            |node, to| {
                node.name = to.unwrap_or_default();
                Ok(())
            },
        );
        does(rows, work, &node.does);
    });
    if let Does::Find { spots, .. } = &node.does {
        rows.section("A Good Place", |rows| place(rows, work, spots));
    }
    rows.section("Only While", |rows| {
        let tests = Lines {
            names: ["Test", "Add Test"],
            shown: Test::to_string,
            read: |_, text| Test::parse(text),
            get: |node| &mut node.when,
            new: Test::is("target"),
        };
        list(rows, work, &node.when, tests);
        if node.when.is_empty() {
            note(
                rows,
                "Such as target, not target, health < 20 or distance target < 5",
            );
        } else {
            let id = work.id;
            work.document
                .toggle(rows, "Only to begin", node.keep, |mind, to| {
                    if let Some(node) = mind.get_mut(id) {
                        node.keep = to;
                    }
                });
        }
    });
    among(rows, work);
    rows.section("How Often", |rows| often(rows, work, node));
    rows.section("Beside It", |rows| {
        for (at, one) in node.during.iter().enumerate() {
            let now = tidy(one.every);
            let name = numbered("Every", at);
            let id = work.id;
            let spec = seconds().range(0.02, DAY);
            work.document
                .number(rows, &name, spec, Some(0.5), now, |mind, to| {
                    let during = mind.get_mut(id).map(|node| &mut node.during);
                    if let Some(one) = during.and_then(|all| all.get_mut(at)) {
                        one.every = to as f32;
                    }
                });
        }
        let tasks = Lines {
            names: ["Task", "Add Task"],
            shown: |one: &Service| one.task.clone(),
            read: |one, text| {
                Ok(Service {
                    task: text.trim().to_owned(),
                    ..one.clone()
                })
            },
            get: |node| &mut node.during,
            new: Service {
                every: 0.5,
                task: "look".into(),
            },
        };
        list(rows, work, &node.during, tasks);
    });
}

fn often(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, node: &NodeDef) {
    let kinds = [
        ("Once", Again::Once),
        ("Several times", Again::Times(2)),
        ("Always", Again::Always),
        ("Until it fails", Again::UntilItFails),
        ("Until it succeeds", Again::UntilItSucceeds),
    ];
    let now = match node.again {
        Again::Times(_) => Again::Times(2),
        again => again,
    };
    work.words(rows, "Is done", &kinds, now, |node, to| node.again = to);
    if let Again::Times(times) = node.again {
        let spec = NumberSpec::whole().range(2.0, 1e6);
        work.number(rows, "Times", spec, 2.0, times as f32, |node, to| {
            node.again = Again::Times(to.round() as u32);
        });
    }
    work.number(
        rows,
        "Chance",
        NumberSpec::percent().range(0.0, 1.0),
        1.0,
        node.chance,
        |node, to| node.chance = to,
    );
    work.number(
        rows,
        "Rests after",
        seconds(),
        0.0,
        node.cooldown,
        |n, to| {
            n.cooldown = to;
        },
    );
    work.number(rows, "At most", seconds(), 0.0, node.limit, |n, to| {
        n.limit = to;
    });
    if node.limit == 0.0 {
        note(rows, "0 is as long as it takes.");
    }
    let kinds = [
        ("As it is", Turns::AsItIs),
        ("The other way round", Turns::Inverted),
        ("Success", Turns::Success),
        ("Failure", Turns::Failure),
    ];
    work.words(rows, "Its end counts", &kinds, node.counts, |node, to| {
        node.counts = to;
    });
}

/// What it counts among those beside it, which its parent has written down.
fn among(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let Some((parent, at)) = work.document.now().parent_of(work.id) else {
        return;
    };
    let id = parent.id;
    match parent.does.clone() {
        Does::Random { weights, .. } => rows.section("Among the Others", |rows| {
            let now = weights.get(at).copied().unwrap_or(1.0);
            let spec = NumberSpec::default().range(0.0, 1000.0).decimals(0, 2);
            work.document
                .number(rows, "Weight", spec, Some(1.0), tidy(now), |mind, to| {
                    let Some(node) = mind.get_mut(id) else {
                        return;
                    };
                    let count = node.children().len();
                    if let Does::Random { weights, .. } = &mut node.does {
                        weights.resize(count, 1.0);
                        weights[at] = to as f32;
                    }
                });
        }),
        Does::Best { scores, .. } => rows.section("How Good It Is", |rows| {
            let own = scores.get(at).cloned().unwrap_or_default();
            // The values are the parent's.
            let node = std::mem::replace(&mut work.id, id);
            score(rows, work, at, &own);
            work.id = node;
        }),
        _ => {}
    }
}

fn scores_of(node: &mut NodeDef, at: usize) -> Option<&mut Vec<Score>> {
    match &mut node.does {
        Does::Best { scores, .. } => scores.get_mut(at),
        _ => None,
    }
}

fn score(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, child: usize, all: &[Score]) {
    let shapes = [
        ("Straight", Shape::Straight),
        ("Slow at first", Shape::Late),
        ("Fast at first", Shape::Early),
        ("Soft", Shape::Soft),
    ];
    for (at, one) in all.iter().enumerate() {
        let mut text = one.of.to_string();
        let (edit, gone) = rows.removable_text(&numbered("By", at), &mut text);
        if gone {
            work.set("Remove Score", |node| {
                if let Some(all) = scores_of(node, child).filter(|all| at < all.len()) {
                    all.remove(at);
                }
                Ok(())
            });
            return;
        }
        if edit.committed && text != one.of.to_string() {
            work.set("Score", |node| {
                let of = Measure::parse(&text)?;
                if let Some(one) = scores_of(node, child).and_then(|all| all.get_mut(at)) {
                    one.of = of;
                }
                Ok(())
            });
        }
        let spec = || NumberSpec::default().range(-1e6, 1e6).decimals(0, 3);
        type End = fn(&mut Score) -> &mut f32;
        let ends: [(&str, f32, f32, End); 2] = [
            ("Bad at", 0.0, one.from, |one| &mut one.from),
            ("Good at", 1.0, one.to, |one| &mut one.to),
        ];
        for (name, usual, now, get) in ends {
            work.number(rows, &numbered(name, at), spec(), usual, now, |node, to| {
                if let Some(one) = scores_of(node, child).and_then(|all| all.get_mut(at)) {
                    *get(one) = to;
                }
            });
        }
        let name = numbered("Rises", at);
        work.words(rows, &name, &shapes, one.shape, |node, to| {
            if let Some(one) = scores_of(node, child).and_then(|all| all.get_mut(at)) {
                one.shape = to;
            }
        });
    }
    if all.is_empty() {
        note(rows, "Without a score it is as good as anything can be.");
    }
    let add = Button::new("Add Score").icon(Icon::Plus);
    if rows.ui().add(add).clicked() {
        work.set("Add Score", |node| {
            let all = scores_of(node, child).ok_or("the node is gone")?;
            all.push(Score {
                of: Measure::Distance("target".into()),
                from: 20.0,
                to: 2.0,
                shape: Shape::Straight,
            });
            Ok(())
        });
    }
}

fn does(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, does: &Does) {
    match does {
        Does::First { .. } | Does::All { .. } | Does::Random { .. } | Does::Nothing => {}
        Does::Best { loyal, .. } => {
            let spec = NumberSpec::percent().range(0.0, 1.0);
            work.number(rows, "Loyal to what goes on", spec, 0.1, *loyal, |n, to| {
                if let Does::Best { loyal, .. } = &mut n.does {
                    *loyal = to;
                }
            });
        }
        Does::Together { until, .. } => {
            let all = [
                ("All have succeeded", Join::All),
                ("One has succeeded", Join::Any),
                ("The first of them is over", Join::Main),
            ];
            work.words(rows, "Until", &all, *until, |node, to| {
                if let Does::Together { until, .. } = &mut node.does {
                    *until = to;
                }
            });
        }
        Does::Mind { file } => mind_file(rows, work, file),
        Does::Wait {
            seconds: time,
            spread,
        } => {
            work.number(rows, "Seconds", seconds(), 1.0, *time, |node, to| {
                if let Does::Wait { seconds, .. } = &mut node.does {
                    *seconds = to;
                }
            });
            work.number(rows, "More or less", seconds(), 0.0, *spread, |node, to| {
                if let Does::Wait { spread, .. } = &mut node.does {
                    *spread = to;
                }
            });
        }
        Does::Go {
            to,
            near,
            speed,
            away,
        } => go(rows, work, to, [*near, *away], *speed),
        Does::Face { to, within, speed } => {
            work.goal(rows, "To", to, |does| match does {
                Does::Face { to, .. } => Some(to),
                _ => None,
            });
            let spec = degrees(0.1, 180.0);
            work.number(rows, "Within", spec, 5.0, *within, |node, to| {
                if let Does::Face { within, .. } = &mut node.does {
                    *within = to;
                }
            });
            let spec = degrees(1.0, 100_000.0);
            work.number(rows, "Each second", spec, 360.0, *speed, |node, to| {
                if let Does::Face { speed, .. } = &mut node.does {
                    *speed = to;
                }
            });
        }
        Does::Animate { name, value } => {
            work.text(rows, "Parameter", name, |node, to| {
                if let Does::Animate { name, .. } = &mut node.does {
                    *name = to;
                }
                Ok(())
            });
            work.value(rows, "Value", value.as_ref(), |does| match does {
                Does::Animate { value, .. } => Some(value),
                _ => None,
            });
            if value.is_none() {
                note(rows, "Without a value it fires a trigger.");
            }
        }
        Does::Play { clip, blend } => {
            let clips = work.available.clips;
            work.picked(rows, "Clip", clips, clip, |node, to| {
                if let Does::Play { clip, .. } = &mut node.does {
                    *clip = to;
                }
                Ok(())
            });
            let spec = seconds().range(0.0, 10.0);
            work.number(rows, "Blends in", spec, 0.15, *blend, |node, to| {
                if let Does::Play { blend, .. } = &mut node.does {
                    *blend = to;
                }
            });
        }
        Does::Sound { sound } => {
            let sounds = work.available.sounds;
            work.picked(rows, "Sound", sounds, sound, |node, to| {
                node.does = Does::Sound { sound: to };
                Ok(())
            });
        }
        Does::Set { key, value } => {
            work.text(rows, "Under", key, |node, to| {
                if let Does::Set { key, .. } = &mut node.does {
                    *key = to;
                }
                Ok(())
            });
            work.value(rows, "Value", value.as_ref(), |does| match does {
                Does::Set { value, .. } => Some(value),
                _ => None,
            });
            if value.is_none() {
                note(rows, "Without a value it forgets it.");
            }
        }
        Does::Tell { event, value, to } => {
            work.text(rows, "Event", event, |node, to| {
                if let Does::Tell { event, .. } = &mut node.does {
                    *event = to;
                }
                Ok(())
            });
            work.value(rows, "With", value.as_ref(), |does| match does {
                Does::Tell { value, .. } => Some(value),
                _ => None,
            });
            work.maybe(rows, "Whom", to.clone(), |node, name| {
                if let Does::Tell { to, .. } = &mut node.does {
                    *to = name;
                }
                Ok(())
            });
        }
        Does::Task { task, with } => {
            let tasks = work.available.tasks;
            work.picked(rows, "Function", tasks, task, |node, to| {
                if let Does::Task { task, .. } = &mut node.does {
                    *task = to;
                }
                Ok(())
            });
            work.value(rows, "With", with.as_ref(), |does| match does {
                Does::Task { with, .. } => Some(with),
                _ => None,
            });
        }
        Does::Find { key, .. } => {
            work.text(rows, "Under", key, |node, to| {
                if let Does::Find { key, .. } = &mut node.does {
                    *key = to;
                }
                Ok(())
            });
        }
    }
}

fn go(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    to: &Goal,
    [near, away]: [f32; 2],
    speed: Option<f32>,
) {
    let flees = away > 0.0;
    let ways = [("There", false), ("Away from it", true)];
    work.words(rows, "Goes", &ways, flees, |node, to| {
        if let Does::Go { away, .. } = &mut node.does {
            *away = if to { 10.0 } else { 0.0 };
        }
    });
    work.goal(rows, "To", to, |does| match does {
        Does::Go { to, .. } => Some(to),
        _ => None,
    });
    if flees {
        let spec = metres().range(0.1, 1000.0);
        work.number(rows, "Until it is off", spec, 10.0, away, |node, to| {
            if let Does::Go { away, .. } = &mut node.does {
                *away = to;
            }
        });
    } else {
        work.number(rows, "Within", metres(), 0.5, near, |node, to| {
            if let Does::Go { near, .. } = &mut node.does {
                *near = to;
            }
        });
    }
    let spec = NumberSpec::default().range(0.0, 1000.0).decimals(0, 2);
    let spec = spec.unit(Unit::SPEED);
    work.number(
        rows,
        "Speed",
        spec,
        0.0,
        speed.unwrap_or(0.0),
        |node, to| {
            if let Does::Go { speed, .. } = &mut node.does {
                *speed = (to >= 0.01).then_some(to);
            }
        },
    );
    if speed.is_none() {
        note(rows, "0 is as fast as it usually walks.");
    }
}

fn mind_file(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, file: &str) {
    let path = work.document.path();
    let folder = path.rsplit_once('/').map_or("", |(folder, _)| folder);
    let folder = folder.to_owned();
    let own = path.to_owned();
    let files: Vec<&str> = (work.available.minds.iter())
        .map(String::as_str)
        .filter(|path| *path != own)
        .collect();
    let spec = AssetSpec {
        kind: AssetKind::Mind.as_str(),
        icon: crate::words::icon_of("mind"),
        available: &files,
    };
    // Something outside the project shows as it is written.
    let shown = resolve_uri(&folder, file).unwrap_or_else(|| file.to_owned());
    let id = work.id;
    work.document
        .file(rows, "File", spec, Some(&shown), |mind, to| {
            let to = to.ok_or("it needs a file")?;
            let node = mind.get_mut(id).ok_or("the node is gone")?;
            node.does = Does::Mind {
                file: relative_uri(&folder, &to),
            };
            Ok(())
        });
}

fn place(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, spots: &minds::SpotsDef) {
    fn of(node: &mut NodeDef) -> Option<&mut minds::SpotsDef> {
        match &mut node.does {
            Does::Find { spots, .. } => Some(spots),
            _ => None,
        }
    }
    let around = spots.around.as_ref().map(Goal::to_string);
    work.maybe(rows, "Around", around, |node, to| {
        let to = to.map(|to| Goal::parse(&to)).transpose()?;
        if let Some(spots) = of(node) {
            spots.around = to;
        }
        Ok(())
    });
    if spots.around.is_none() {
        note(rows, "Nothing is around the character itself.");
    }
    let id = work.id;
    let mut values = [spots.within.map(tidy)];
    let spec = metres().range(0.0, 10_000.0);
    let edit = rows.between("Within", &mut values, spec, Some([0.0, 10.0]));
    work.document.apply("Within", edit, |mind| {
        let spots = mind.get_mut(id).and_then(of);
        if let (Some(spots), [within]) = (spots, values) {
            spots.within = within.map(|value| value as f32);
        }
        Ok(())
    });
    type Named = fn(&mut minds::SpotsDef) -> &mut Option<String>;
    let names: [(&str, &Option<String>, Named); 4] = [
        ("Hidden from", &spots.hidden_from, |s| &mut s.hidden_from),
        ("Seeing", &spots.seeing, |s| &mut s.seeing),
        ("Better near", &spots.near, |s| &mut s.near),
        ("Better far from", &spots.away_from, |s| &mut s.away_from),
    ];
    for (name, now, get) in names {
        work.maybe(rows, name, now.clone(), |node, to| {
            if let Some(spots) = of(node) {
                *get(spots) = to;
            }
            Ok(())
        });
    }
    work.number(
        rows,
        "Off others",
        metres(),
        0.0,
        spots.apart,
        |node, to| {
            if let Some(spots) = of(node) {
                spots.apart = to;
            }
        },
    );
    let spec = NumberSpec::whole().range(1.0, 256.0);
    let tries = spots.tries as f32;
    work.number(rows, "Places looked at", spec, 64.0, tries, |node, to| {
        if let Some(spots) = of(node) {
            spots.tries = to.round() as u32;
        }
    });
}
