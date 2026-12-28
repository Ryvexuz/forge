//! What is inside of the files that have an editor of their own: cutscenes, materials, effects,
//! menus, minds, animation graphs, sound banks, decals, texts, scripts and settings.
//!
//! All of them are one tree of plain values, so the same few commands read and change every kind.
//! What a file may say is up to its editor, which checks each change ([`Desk::set_content`]).

use std::collections::BTreeMap;

use foundation::json::JsonValue;
use reflect::command::{Anything, Call, Commands, Effect, Loose, Nothing};
use reflect::reflect;

use super::{Desk, command};

/// Fields that say which of several things a table is. With another word, all the rest is another
/// thing too.
const TAGS: [&str; 3] = ["kind", "do", "type"];
/// They say what file it is, and nobody has to repeat them.
const HEAD: [&str; 2] = ["format", "version"];

/// One step on the way into a tree.
#[derive(Clone, Debug, PartialEq)]
enum Way {
    Name(String),
    /// From 0.
    Entry(usize),
}

/// Where a text such as `emitters.Smoke.size` leads.
struct Place {
    ways: Vec<Way>,
    /// The end of it that is not there yet.
    missing: Vec<String>,
}

/// The longest of `names` that `at` begins with, and what comes after it. Names can have dots.
fn longest<'n>(at: &str, names: impl Iterator<Item = &'n str>) -> Option<(usize, &'n str)> {
    let fits = |name: &str| {
        let rest = at.strip_prefix(name)?;
        (rest.is_empty() || rest.starts_with('.')).then_some(name.len())
    };
    let all = names.filter_map(|name| Some((fits(name)?, name)));
    all.max_by_key(|(length, _)| *length)
}

fn after(at: &str, length: usize) -> &str {
    at.get(length + 1..).unwrap_or("")
}

/// How entries of a list are called.
fn name_of(entry: &JsonValue) -> Option<&str> {
    entry.get("name").and_then(JsonValue::as_str)
}

fn entry_of(items: &[JsonValue], at: &str) -> Option<(usize, usize)> {
    let word = at.split('.').next().unwrap_or(at);
    if let Ok(number) = word.parse::<usize>() {
        return (1..=items.len())
            .contains(&number)
            .then_some((word.len(), number - 1));
    }
    if let Some(id) = word.strip_prefix('#') {
        let is = |item: &JsonValue| match item.get("id") {
            Some(JsonValue::Int(own)) => id == own.to_string(),
            Some(JsonValue::String(own)) => id == own,
            _ => false,
        };
        return Some((word.len(), items.iter().position(is)?));
    }
    let (length, name) = longest(at, items.iter().filter_map(name_of))?;
    let index = items.iter().position(|item| name_of(item) == Some(name))?;
    Some((length, index))
}

fn listed(items: &[JsonValue]) -> String {
    let names: Vec<&str> = items.iter().filter_map(name_of).take(20).collect();
    match names[..] {
        [] => format!("it has {} entries, from 1", items.len()),
        _ => format!("there is {}", names.join(", ")),
    }
}

fn find(values: &JsonValue, at: &str) -> Result<Place, String> {
    let mut here = values;
    let mut rest = at;
    let mut ways = Vec::new();
    while !rest.is_empty() {
        let before = at[..at.len() - rest.len()].trim_end_matches('.');
        match here {
            JsonValue::Object(map) => {
                let Some((length, name)) = longest(rest, map.keys().map(String::as_str)) else {
                    let missing = rest.split('.').map(str::to_owned).collect();
                    return Ok(Place { ways, missing });
                };
                here = &map[name];
                ways.push(Way::Name(name.to_owned()));
                rest = after(rest, length);
            }
            JsonValue::Array(items) => {
                let (length, index) = entry_of(items, rest).ok_or_else(|| {
                    format!("there is no `{rest}` in `{before}`: {}", listed(items))
                })?;
                here = &items[index];
                ways.push(Way::Entry(index));
                rest = after(rest, length);
            }
            _ => return Err(format!("`{before}` has nothing inside, so no `{rest}`")),
        }
    }
    let missing = Vec::new();
    Ok(Place { ways, missing })
}

fn get<'v>(values: &'v JsonValue, ways: &[Way]) -> Option<&'v JsonValue> {
    ways.iter().try_fold(values, |here, way| match (here, way) {
        (JsonValue::Object(map), Way::Name(name)) => map.get(name),
        (JsonValue::Array(items), Way::Entry(index)) => items.get(*index),
        _ => None,
    })
}

fn get_mut<'v>(values: &'v mut JsonValue, ways: &[Way]) -> Option<&'v mut JsonValue> {
    ways.iter().try_fold(values, |here, way| match (here, way) {
        (JsonValue::Object(map), Way::Name(name)) => map.get_mut(name),
        (JsonValue::Array(items), Way::Entry(index)) => items.get_mut(*index),
        _ => None,
    })
}

/// Puts a value at a place, with the tables around it that are left out so far.
fn put(values: &mut JsonValue, place: &Place, value: JsonValue) -> Result<(), String> {
    let gone = || "the place is not there any more".to_owned();
    let here = get_mut(values, &place.ways).ok_or_else(gone)?;
    let Some((first, inside)) = place.missing.split_first() else {
        *here = value;
        return Ok(());
    };
    let JsonValue::Object(map) = here else {
        return Err(gone());
    };
    let value = inside.iter().rev().fold(value, |value, name| {
        JsonValue::Object([(name.clone(), value)].into())
    });
    map.insert(first.clone(), value);
    Ok(())
}

/// An empty table is a list and a table with names at once.
fn is_empty(value: &JsonValue) -> bool {
    matches!(value, JsonValue::Array(items) if items.is_empty())
}

/// Tables with names take over what is given and keep the rest. Everything else is replaced.
fn merge(old: &mut JsonValue, new: JsonValue) {
    if matches!(old, JsonValue::Object(_)) && is_empty(&new) {
        return;
    }
    let (JsonValue::Object(into), JsonValue::Object(from)) = (&mut *old, &new) else {
        *old = new;
        return;
    };
    let other =
        |tag: &&str| matches!((into.get(*tag), from.get(*tag)), (Some(a), Some(b)) if a != b);
    if TAGS.iter().any(other) {
        *old = new;
        return;
    }
    let JsonValue::Object(from) = new else {
        return;
    };
    for (name, value) in from {
        match into.get_mut(&name) {
            Some(old) => merge(old, value),
            None => {
                into.insert(name, value);
            }
        }
    }
}

/// `at` in words that lead there again.
fn shown(ways: &[Way]) -> String {
    let words = ways.iter().map(|way| match way {
        Way::Name(name) => name.clone(),
        Way::Entry(index) => (index + 1).to_string(),
    });
    words.collect::<Vec<_>>().join(".")
}

/// The calls that turn what a file said into what it says now, as few and as small as can be.
pub fn content_calls(path: &str, before: &JsonValue, now: &JsonValue) -> Vec<Call> {
    let calls = Vec::new();
    let mut all = Differences {
        path,
        whole: [before, now],
        calls,
    };
    all.at(before, now, &mut Vec::new());
    all.calls
}

struct Differences<'a> {
    path: &'a str,
    whole: [&'a JsonValue; 2],
    calls: Vec<Call>,
}

impl Differences<'_> {
    fn call(&mut self, ways: &[Way], name: &str, more: Option<(&str, Loose)>) {
        let mut inputs = vec![("path", Loose::from(self.path))];
        if !ways.is_empty() {
            inputs.push(("at", shown(ways).as_str().into()));
        }
        inputs.extend(more);
        let inputs = inputs
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value));
        let call = Call::new(name, Loose::Map(inputs.collect()));
        self.calls.push(call);
    }

    /// Whether the words for a place lead there. A dot in a name can lead somewhere else.
    fn clear(&self, ways: &[Way]) -> bool {
        let words = shown(ways);
        let leads = |values: &&JsonValue| match find(values, &words) {
            Ok(place) => place.ways == ways || !place.missing.is_empty(),
            Err(_) => false,
        };
        self.whole.iter().all(leads)
    }

    fn at(&mut self, before: &JsonValue, now: &JsonValue, ways: &mut Vec<Way>) {
        if before == now {
            return;
        }
        match (before, now) {
            (JsonValue::Object(old), JsonValue::Object(new)) => {
                let goes_in = |name: &String| match (old.get(name), new.get(name)) {
                    (Some(_), None) => true,
                    (Some(a), Some(b)) => {
                        a != b && matches!(b, JsonValue::Object(_) | JsonValue::Array(_))
                    }
                    _ => false,
                };
                let mut clear = TAGS.iter().all(|tag| old.get(*tag) == new.get(*tag));
                for name in old.keys().filter(|name| goes_in(name)) {
                    ways.push(Way::Name(name.clone()));
                    clear &= self.clear(ways);
                    ways.pop();
                }
                if !clear {
                    return self.put(now, ways);
                }
                let mut own = BTreeMap::new();
                for name in old.keys().filter(|name| goes_in(name)) {
                    ways.push(Way::Name(name.clone()));
                    match new.get(name) {
                        None => self.call(ways, "content.remove", None),
                        Some(value) => self.at(&old[name], value, ways),
                    }
                    ways.pop();
                }
                for (name, value) in new {
                    if old.get(name) != Some(value) && !goes_in(name) {
                        own.insert(name.clone(), Loose::from_json(value));
                    }
                }
                if !own.is_empty() {
                    let to = Some(("to", Loose::Map(own)));
                    self.call(ways, "content.change", to);
                }
            }
            (JsonValue::Array(old), JsonValue::Array(new))
                if old.len() == new.len()
                    && new.iter().any(|v| matches!(v, JsonValue::Object(_))) =>
            {
                for (index, (old, new)) in old.iter().zip(new).enumerate() {
                    ways.push(Way::Entry(index));
                    self.at(old, new, ways);
                    ways.pop();
                }
            }
            _ => self.put(now, ways),
        }
    }

    fn put(&mut self, now: &JsonValue, ways: &[Way]) {
        let value = Some(("value", Loose::from_json(now)));
        self.call(ways, "content.put", value);
    }
}

// --- Commands ----------------------------------------------------------------

const AT: &str = "Where in it, such as `emitters.Smoke.size`. An entry of a list goes by its name, by \
                  its number from 1, or by its `id` as in `nodes.#7`. Without it, all of the file.";

reflect! {
    #[reflect(version = 1)]
    pub struct File {
        #[reflect(help = "A file of the project, or `words` for the texts of all languages.")]
        path: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Described {
        text: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Within {
        #[reflect(help = "A file of the project, or `words` for the texts of all languages.")]
        path: String,
        #[reflect(help = AT)]
        at: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Found {
        #[reflect(help = "Nothing for what is left out, which has its usual value.")]
        value: Anything
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Change {
        #[reflect(help = "A file of the project, or `words` for the texts of all languages.")]
        path: String,
        #[reflect(help = AT)]
        at: Option<String>,
        #[reflect(help = "In a table with names, only what is named here changes. Everything else is \
                          replaced.")]
        to: Anything
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Put {
        #[reflect(help = "A file of the project, or `words` for the texts of all languages.")]
        path: String,
        #[reflect(help = AT)]
        at: Option<String>,
        #[reflect(help = "It takes the place of all that was there. For a script it is its text.")]
        value: Anything
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Add {
        #[reflect(help = "A file of the project, or `words` for the texts of all languages.")]
        path: String,
        #[reflect(help = "The list or the table with names, such as `emitters` or `events`.")]
        at: String,
        value: Anything,
        #[reflect(help = "In a table with names: what it is called there.")]
        name: Option<String>,
        #[reflect(min = 1.0, help = "In a list: the number of the entry that it comes before. Without \
                                   it, it is the last.")]
        before: Option<u64>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Added {
        #[reflect(help = "Where it is now.")]
        at: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Remove {
        #[reflect(help = "A file of the project, or `words` for the texts of all languages.")]
        path: String,
        #[reflect(help = "An entry of a list, or a field, which has its usual value then.")]
        at: String
    }
}

/// What a step is called.
fn label(what: &str, at: &str) -> String {
    match at {
        "" => format!("{what} All"),
        at => format!("{what} {at}"),
    }
}

fn change<D: Desk>(desk: &mut D, what: Change) -> Result<Nothing, String> {
    let at = what.at.unwrap_or_default();
    let mut values = desk.content(&what.path)?;
    let place = find(&values, &at)?;
    let to = what.to.0.json();
    match get_mut(&mut values, &place.ways) {
        Some(old) if place.missing.is_empty() => merge(old, to),
        _ => put(&mut values, &place, to)?,
    }
    desk.set_content(&what.path, &label("Change", &at), &values)?;
    Ok(Nothing {})
}

fn replace<D: Desk>(desk: &mut D, what: Put) -> Result<Nothing, String> {
    let at = what.at.unwrap_or_default();
    let mut values = desk.content(&what.path)?;
    let mut value = what.value.0.json();
    if at.is_empty()
        && let (JsonValue::Object(old), JsonValue::Object(new)) = (&values, &mut value)
    {
        for name in HEAD {
            if let (Some(own), false) = (old.get(name), new.contains_key(name)) {
                new.insert(name.to_owned(), own.clone());
            }
        }
    }
    let place = find(&values, &at)?;
    put(&mut values, &place, value)?;
    desk.set_content(&what.path, &label("Replace", &at), &values)?;
    Ok(Nothing {})
}

fn add_entry<D: Desk>(desk: &mut D, what: Add) -> Result<Added, String> {
    let at = what.at;
    let mut values = desk.content(&what.path)?;
    let mut place = find(&values, &at)?;
    let value = what.value.0.json();
    // One that is left out is empty.
    if !place.missing.is_empty() {
        let new = match what.name {
            Some(_) => JsonValue::Object([].into()),
            None => JsonValue::Array(Vec::new()),
        };
        put(&mut values, &place, new)?;
        place.ways.extend(place.missing.drain(..).map(Way::Name));
    }
    match (get_mut(&mut values, &place.ways), what.name) {
        (Some(JsonValue::Array(items)), None) => {
            let index = match what.before {
                None => items.len(),
                Some(number) if number as usize <= items.len() => number as usize - 1,
                Some(number) => {
                    return Err(format!(
                        "`{at}` has no entry {number}, only {}",
                        items.len()
                    ));
                }
            };
            items.insert(index, value);
            place.ways.push(Way::Entry(index));
        }
        (Some(JsonValue::Object(map)), Some(name)) => {
            if map.contains_key(&name) {
                return Err(format!("`{at}` has a `{name}` already"));
            }
            map.insert(name.clone(), value);
            place.ways.push(Way::Name(name));
        }
        (Some(JsonValue::Array(_)), Some(_)) => {
            return Err(format!(
                "`{at}` is a list, so what is added has no `name` beside it"
            ));
        }
        (Some(JsonValue::Object(_)), None) => {
            return Err(format!(
                "`{at}` is a table with names, and `name` is missing"
            ));
        }
        _ => return Err(format!("nothing can be added to `{at}`, which is no list")),
    }
    let now = shown(&place.ways);
    desk.set_content(&what.path, &label("Add", &now), &values)?;
    Ok(Added { at: now })
}

fn remove<D: Desk>(desk: &mut D, what: Remove) -> Result<Nothing, String> {
    let mut values = desk.content(&what.path)?;
    let place = find(&values, &what.at)?;
    if !place.missing.is_empty() {
        return Err(format!("there is no `{}`", what.at));
    }
    let Some((last, above)) = place.ways.split_last() else {
        return Err("`at` does not say what to remove".to_owned());
    };
    match (get_mut(&mut values, above), last) {
        (Some(JsonValue::Object(map)), Way::Name(name)) => {
            map.remove(name);
        }
        (Some(JsonValue::Array(items)), Way::Entry(index)) => {
            items.remove(*index);
        }
        _ => return Err(format!("there is no `{}`", what.at)),
    }
    desk.set_content(&what.path, &label("Remove", &what.at), &values)?;
    Ok(Nothing {})
}

pub(super) fn add<D: Desk + 'static>(all: &mut Commands<D>) {
    use Effect::{Changes, Looks};
    let help = "Says what a file like this one can say: a cutscene, material, effect, menu, mind, \
                animation graph, sound bank, decal, the texts, or `input.toml` and `network.toml` \
                beside the levels, which need not be there yet.";
    let describe = |desk: &mut D, what: File| {
        let text = desk.describe_content(&what.path)?;
        Ok(Described { text })
    };
    all.add(command(
        ("content.describe", "Describe Contents", help),
        Looks,
        describe,
    ));
    let help = "What is in a cutscene, material, effect, menu, mind, animation graph, sound bank, \
                decal, script, the texts or settings, also if it is not saved yet.";
    let read = |desk: &mut D, what: Within| {
        let values = desk.content(&what.path)?;
        let place = find(&values, what.at.as_deref().unwrap_or(""))?;
        let value = get(&values, &place.ways).filter(|_| place.missing.is_empty());
        let value = Anything(value.map_or(Loose::None, Loose::from_json));
        Ok(Found { value })
    };
    all.add(command(
        ("content.read", "Read Contents", help),
        Looks,
        read,
    ));
    let help = "Changes fields in a cutscene, material, effect, menu, mind, animation graph, sound \
                bank, decal, the texts or settings, with the checks of its editor. `file.save` writes it.";
    let new = ("content.change", "Change Contents", help);
    all.add(command(new, Changes, change));
    let help = "Replaces all of a script or another file, or something in it.";
    all.add(command(
        ("content.put", "Replace Contents", help),
        Changes,
        replace,
    ));
    let help = "Adds something to a list or a table with names in a file: an emitter, a node, a role, \
                an event, a part of a menu.";
    all.add(command(
        ("content.add", "Add to Contents", help),
        Changes,
        add_entry,
    ));
    let help = "Removes something from a list or a table with names in a file, or lets a field have \
                its usual value again.";
    all.add(command(
        ("content.remove", "Remove from Contents", help),
        Changes,
        remove,
    ));
}

#[cfg(test)]
mod tests {
    use foundation::json::parse_json;

    use super::*;

    const EFFECT: &str = r#"{
        "format": "x", "version": 1, "a.b": { "c": 1 },
        "emitters": [
            { "name": "Smoke", "size": 2, "shape": { "kind": "ring", "radius": 1 } },
            { "name": "Smoke.dark", "id": 7, "size": 3 }
        ]
    }"#;

    fn at(place: &str) -> Option<JsonValue> {
        let values = parse_json(EFFECT).unwrap();
        let place = find(&values, place).unwrap();
        place
            .missing
            .is_empty()
            .then(|| get(&values, &place.ways).unwrap().clone())
    }

    #[test]
    fn places_go_by_names_numbers_and_ids() {
        for place in [
            "emitters.2.size",
            "emitters.#7.size",
            "emitters.Smoke.dark.size",
        ] {
            assert_eq!(at(place), Some(JsonValue::Int(3)), "{place}");
        }
        assert_eq!(at("emitters.Smoke.size"), Some(JsonValue::Int(2)));
        assert_eq!(at("a.b.c"), Some(JsonValue::Int(1)));
        assert_eq!(at("emitters.1.delay"), None);
        let values = parse_json(EFFECT).unwrap();
        let wrong = |place: &str| find(&values, place).err().unwrap();
        assert!(wrong("emitters.Fire.size").contains("there is Smoke, Smoke.dark"));
        assert!(wrong("emitters.3").contains("no `3` in `emitters`"));
        assert!(wrong("version.x").contains("`version` has nothing inside"));
    }

    #[test]
    fn a_change_keeps_what_it_does_not_name() {
        let mut values = parse_json(EFFECT).unwrap();
        let place = find(&values, "emitters.1").unwrap();
        let old = get_mut(&mut values, &place.ways).unwrap();
        merge(
            old,
            parse_json(r#"{ "size": 5, "shape": { "radius": 4 } }"#).unwrap(),
        );
        let shape = parse_json(r#"{ "kind": "ring", "radius": 4 }"#).unwrap();
        assert_eq!(old.get("shape"), Some(&shape));
        assert_eq!(name_of(old), Some("Smoke"));
        // Another kind has nothing of the old one.
        merge(
            old,
            parse_json(r#"{ "shape": { "kind": "box" } }"#).unwrap(),
        );
        assert_eq!(old.get("shape").unwrap().get("radius"), None);
        // An empty table of a script names nothing.
        let before = old.clone();
        merge(old, JsonValue::Array(Vec::new()));
        assert_eq!(*old, before);
    }

    #[test]
    fn differences_are_small_calls() {
        let before = parse_json(EFFECT).unwrap();
        let mut now = before.clone();
        for (at, to) in [
            ("emitters.1.shape.radius", 9),
            ("a.b.c", 2),
            ("emitters.2.size", 4),
        ] {
            let place = find(&now, at).unwrap();
            put(&mut now, &place, JsonValue::Int(to)).unwrap();
        }
        let calls = content_calls("a.bsfx", &before, &now);
        let calls: Vec<String> = calls.iter().map(Call::to_string).collect();
        assert_eq!(
            calls,
            [
                "content.change({ at = \"a.b\", path = \"a.bsfx\", to = { c = 2 } })",
                "content.change({ at = \"emitters.1.shape\", path = \"a.bsfx\", to = { radius = 9 } })",
                "content.change({ at = \"emitters.2\", path = \"a.bsfx\", to = { size = 4 } })",
            ]
        );
    }

    #[test]
    fn a_name_that_leads_elsewhere_is_replaced_with_what_is_around_it() {
        let before = parse_json(r#"{ "a": { "b": { "c": 1 } }, "a.b": 5 }"#).unwrap();
        let now = parse_json(r#"{ "a": { "b": { "c": 2 } }, "a.b": 5 }"#).unwrap();
        let calls = content_calls("x", &before, &now);
        assert_eq!(calls[0].inputs.get("at"), Some(&"a".into()), "{calls:?}");
    }
}
