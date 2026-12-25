//! The rows for scripts and for the values they read.

use super::*;

pub(super) fn script(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    script_file(rows, work, "Script file");
    let level = work.session.editor.level();
    let paths = work.values(|parts| Some(asset_path(level, &parts.script.as_ref()?.asset)));
    if let Some(problem) = paths.iter().find_map(|path| work.wrong.get(path)) {
        rows.row("Problem", None, |ui, _, _| {
            let text = RichText::new(problem).color(Palette::of(ui).error);
            ui.add(studio_ui::egui::Label::new(text).truncate())
                .on_hover_text(problem);
        });
    }
    rows.row("Text", None, |ui, _, _| {
        if ui
            .add(Button::new("Edit Script").icon(Icon::Script))
            .clicked()
        {
            work.picked = Some("edit_script");
        }
    });
    value_rows(rows, work, |parts| {
        parts.script.as_mut().map(|script| &mut script.params)
    });
}

pub(super) fn script_file(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, name: &str) {
    work.file(
        rows,
        name,
        AssetKind::Script,
        |parts| parts.script.as_ref().map(|script| &script.asset),
        |parts, asset| {
            parts.script = asset.map(|asset| match parts.script.take() {
                Some(script) => Script { asset, ..script },
                None => Script {
                    asset,
                    ..Script::default()
                },
            });
        },
    );
}

type Map = BTreeMap<String, Value>;

/// Rows for the values that all have under the same name and of one type.
fn value_rows(
    rows: &mut Rows<'_, '_>,
    work: &mut Work<'_>,
    map: fn(&mut Components) -> Option<&mut Map>,
) {
    let maps: Vec<Map> = work.read(&mut |c| map(c), Clone::clone);
    let Some(first) = maps.first().filter(|_| maps.len() == work.ids.len()) else {
        return;
    };
    for (key, sample) in first {
        let kind = sample.type_name();
        let same = |map: &Map| map.get(key).is_some_and(|v| v.type_name() == kind);
        if !maps.iter().all(same) {
            continue;
        }
        let all = || maps.iter().map(|map| &map[key]);
        let (edit, after): (Edit, Vec<Value>) = match sample {
            Value::Bool(_) => {
                let mut on: Vec<bool> = all().map(|v| *v == Value::Bool(true)).collect();
                let edit = rows.toggle(key, &mut on, None);
                (edit, on.into_iter().map(Value::Bool).collect())
            }
            Value::Number(_) => {
                let number = |value: &Value| match value {
                    Value::Number(number) => *number,
                    _ => 0.0,
                };
                let mut numbers: Vec<f64> = all().map(number).collect();
                let edit = rows.number(key, &mut numbers, NumberSpec::default(), None);
                (edit, numbers.into_iter().map(Value::Number).collect())
            }
            Value::Vec3(_) => {
                let vector = |value: &Value| match value {
                    Value::Vec3(vector) => vector.map(tidy),
                    _ => [0.0; 3],
                };
                let mut vectors: Vec<[f64; 3]> = all().map(vector).collect();
                let edit = rows.vector(key, &mut vectors, NumberSpec::default(), None);
                let after = vectors.into_iter();
                (
                    edit,
                    after.map(|v| Value::Vec3(v.map(|v| v as f32))).collect(),
                )
            }
            Value::Text(_) => {
                let text = |value: &Value| match value {
                    Value::Text(text) => text.clone(),
                    _ => String::new(),
                };
                let mut texts: Vec<String> = all().map(text).collect();
                let edit = rows.whole_text(key, &mut texts);
                (edit, texts.into_iter().map(Value::Text).collect())
            }
            Value::Entity(_) => {
                let editor = &work.session.editor;
                let name = |value: &Value| match value {
                    Value::Entity(id) => editor.name(*id).unwrap_or("Nothing").to_owned(),
                    _ => String::new(),
                };
                let mut names: Vec<String> = all().map(name).collect();
                let edit = rows.whole_text(key, &mut names);
                if !edit.any() {
                    continue;
                }
                match named(editor, names[0].trim()) {
                    Ok(id) => (edit, vec![Value::Entity(id); maps.len()]),
                    Err(problem) => {
                        work.steps.problem = Some(problem);
                        continue;
                    }
                }
            }
            Value::Asset(asset) => {
                let asset = work.session.editor.level().assets.get(asset);
                let (path, kind) = asset.map(|asset| (asset.path.clone(), asset.kind)).unzip();
                let kind = kind.unwrap_or(AssetKind::Model);
                let mut paths = vec![path; maps.len()];
                let edit = file_row(rows, key, kind, work.files, &mut paths);
                let ids = work.ids;
                work.steps.apply(work.session, edit, |session, token| {
                    let wanted = match paths.first() {
                        Some(Some(path)) => Some(session.use_file(path, key, token)?),
                        _ => None,
                    };
                    let editor = &mut session.editor;
                    editor.change_components(key, Some(token), ids, |_, parts| {
                        if let Some(map) = map(parts) {
                            match &wanted {
                                Some(name) => {
                                    map.insert(key.clone(), Value::Asset(name.clone()));
                                }
                                None => {
                                    map.remove(key);
                                }
                            }
                        }
                    })
                });
                continue;
            }
        };
        work.apply(key, edit, |at, parts| {
            if let Some(map) = map(parts) {
                map.insert(key.clone(), after[at].clone());
            }
        });
    }
}

/// The only object of this name.
pub(super) fn named(editor: &LevelEditor, name: &str) -> Result<u64, String> {
    let mut all = editor.objects().filter(|&id| editor.name(id) == Some(name));
    match (all.next(), all.next()) {
        (Some(id), None) => Ok(id),
        (Some(_), Some(_)) => Err(format!("more than one object is called “{name}”")),
        (None, _) => Err(format!("no object is called “{name}”")),
    }
}

/// Values that scripts read from the object.
pub(super) fn values(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, line: &mut String) {
    rows.section("Values", |rows| {
        value_rows(rows, work, |parts| Some(&mut parts.properties));
        let mut wanted = None;
        rows.row("New value", None, |ui, id, width| {
            let out = TextField::new("New value")
                .hint("name = 5, true or text")
                .width(width)
                .id(id)
                .show(ui, line);
            if out.edit.committed && !line.trim().is_empty() {
                wanted = Some(std::mem::take(line));
            }
        });
        if let Some(line) = wanted {
            let (name, value) = line.split_once('=').unwrap_or((&line, ""));
            let (name, value) = (name.trim(), read_value(value.trim()));
            work.apply("Add Value", Edit::INSTANT, |_, parts| {
                match &value {
                    Some(value) => parts.properties.insert(name.to_owned(), value.clone()),
                    // A name alone takes the value away.
                    None => parts.properties.remove(name),
                };
            });
        }
    });
}

fn read_value(text: &str) -> Option<Value> {
    Some(match text {
        "" => return None,
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        _ => match text.parse::<f64>() {
            Ok(number) if number.is_finite() => Value::Number(number),
            _ => Value::Text(text.to_owned()),
        },
    })
}
