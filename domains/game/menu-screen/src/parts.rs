//! Changes to the tree of parts. Parts are known by their ids, which stay when
//! others come and go.

use std::collections::BTreeSet;

use game_ui::{Part, PartDef, ScreenDef};

/// Gives an id of its own to every part that has none, or one that another
/// part has.
pub fn give_ids(screen: &mut ScreenDef) {
    let mut used = BTreeSet::new();
    screen.root.walk(&mut |_, part| {
        used.insert(part.id);
    });
    let mut next = used.last().copied().unwrap_or(0) + 1;
    let mut seen = BTreeSet::from([0]);
    screen.root.walk_mut(&mut |part| {
        if !seen.insert(part.id) {
            part.id = next;
            next += 1;
            seen.insert(part.id);
        }
    });
}

/// Where a part is, from the root on.
pub fn path_of(screen: &ScreenDef, id: u32) -> Option<Vec<usize>> {
    let mut found = None;
    screen.root.walk(&mut |path, part| {
        if part.id == id {
            found = Some(path.to_vec());
        }
    });
    found
}

pub fn get(screen: &ScreenDef, id: u32) -> Option<&PartDef> {
    screen.root.at(&path_of(screen, id)?)
}

pub fn get_mut(screen: &mut ScreenDef, id: u32) -> Option<&mut PartDef> {
    let path = path_of(screen, id)?;
    screen.root.at_mut(&path)
}

/// The part that another one is in, and its place there.
pub fn parent_of(screen: &ScreenDef, id: u32) -> Option<(&PartDef, usize)> {
    let path = path_of(screen, id)?;
    let (&last, above) = path.split_last()?;
    Some((screen.root.at(above)?, last))
}

/// Those of `ids` that are in no other one of them, as they come in the tree.
/// The root is not among them, for it cannot go.
pub fn outermost(screen: &ScreenDef, ids: &[u32]) -> Vec<u32> {
    fn go(part: &PartDef, ids: &[u32], out: &mut Vec<u32>) {
        for child in &part.children {
            if ids.contains(&child.id) {
                out.push(child.id);
            } else {
                go(child, ids, out);
            }
        }
    }
    let mut out = Vec::new();
    go(&screen.root, ids, &mut out);
    out
}

/// What parts are called that have no name of their own.
pub fn title(part: &PartDef) -> String {
    if !part.name.is_empty() {
        return part.name.clone();
    }
    let words = part.text.iter().map(|piece| {
        let key = words::taken_apart(&piece.text).map(|(key, _)| key);
        key.unwrap_or_else(|| words::without_marks(&piece.text).into_owned())
    });
    let text: String = words.collect();
    let short: String = text.trim().chars().take(24).collect();
    if !short.is_empty() {
        return format!("“{short}”");
    }
    kind_name(part.part).to_owned()
}

pub fn kind_name(part: Part) -> &'static str {
    match part {
        Part::Row => "Row",
        Part::Column => "Column",
        Part::Stack => "Stack",
        Part::Grid => "Grid",
        Part::Scroll => "Scroll Area",
        Part::Label => "Text",
        Part::Image => "Picture",
        Part::Button => "Button",
        Part::Toggle => "Switch",
        Part::Slider => "Slider",
        Part::Field => "Text Field",
    }
}

/// A part of this kind that can be seen at once.
pub fn new_part(part: Part) -> PartDef {
    let new = PartDef::new(part);
    match part {
        Part::Label => PartDef::label("Text"),
        Part::Button => new.holding([PartDef::label("Button")]),
        Part::Image => new.with("width", 160.0).with("height", 160.0),
        Part::Row | Part::Column | Part::Stack | Part::Grid => new.with("gap", 12.0),
        Part::Scroll => new.with("gap", 12.0).with("height", 300.0),
        Part::Field => new.with("hint", "Type here"),
        Part::Toggle | Part::Slider => new,
    }
}

/// A name that no part has yet: `start`, `start_2` and so on.
pub fn free_name(taken: &BTreeSet<String>, wanted: &str) -> String {
    let numbered = (2..).map(|number| format!("{wanted}_{number}"));
    let mut names = std::iter::once(wanted.to_owned()).chain(numbered);
    names.find(|name| !taken.contains(name)).unwrap_or_default()
}

pub fn names(screen: &ScreenDef) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    screen.root.walk(&mut |_, part| {
        if !part.name.is_empty() {
            names.insert(part.name.clone());
        }
    });
    names
}

/// Puts parts into another one, in front of its child number `at`, and gives
/// them ids and names that are free. Returns the ids.
pub fn insert(
    screen: &mut ScreenDef,
    parent: u32,
    at: usize,
    new: Vec<PartDef>,
) -> Result<Vec<u32>, String> {
    let mut taken = names(screen);
    let mut next = 0;
    screen.root.walk(&mut |_, part| next = next.max(part.id));
    let into = get_mut(screen, parent).ok_or("the part is gone")?;
    if !into.part.holds() {
        return Err(format!("nothing can be inside a {}", into.part.word()));
    }
    let mut ids = Vec::new();
    for (place, mut part) in (at.min(into.children.len())..).zip(new) {
        part.walk_mut(&mut |part| {
            next += 1;
            part.id = next;
            if !part.name.is_empty() {
                part.name = free_name(&taken, &part.name);
                taken.insert(part.name.clone());
            }
        });
        ids.push(part.id);
        into.children.insert(place, part);
    }
    Ok(ids)
}

/// Takes parts out and returns them.
pub fn take(screen: &mut ScreenDef, ids: &[u32]) -> Vec<PartDef> {
    fn go(part: &mut PartDef, ids: &[u32], out: &mut Vec<PartDef>) {
        for mut child in std::mem::take(&mut part.children) {
            if ids.contains(&child.id) {
                out.push(child);
            } else {
                go(&mut child, ids, out);
                part.children.push(child);
            }
        }
    }
    let mut out = Vec::new();
    go(&mut screen.root, ids, &mut out);
    out
}

/// Moves parts into `parent`, in front of `before` or to the end.
pub fn move_to(
    screen: &mut ScreenDef,
    ids: &[u32],
    parent: u32,
    before: Option<u32>,
) -> Result<(), String> {
    let ids = outermost(screen, ids);
    for &id in &ids {
        let inside = get(screen, id).is_some_and(|part| {
            let mut inside = false;
            part.walk(&mut |_, part| inside |= part.id == parent);
            inside
        });
        if inside {
            return Err("a part cannot go into itself".to_owned());
        }
    }
    let holds = get(screen, parent).is_some_and(|part| part.part.holds());
    if !holds {
        return Err("nothing can be inside this".to_owned());
    }
    let parts = take(screen, &ids);
    let into = get_mut(screen, parent).ok_or("the part is gone")?;
    let at = before.and_then(|before| into.children.iter().position(|c| c.id == before));
    let at = at.unwrap_or(into.children.len());
    into.children.splice(at..at, parts);
    Ok(())
}

/// Puts parts that have the same parent into a new one in their place. Returns
/// its id.
pub fn wrap(screen: &mut ScreenDef, ids: &[u32], part: Part) -> Result<u32, String> {
    let ids = outermost(screen, ids);
    let first = *ids.first().ok_or("nothing is selected")?;
    let (parent, at) = parent_of(screen, first).ok_or("the part is gone")?;
    let (parent, siblings) = (parent.id, &parent.children);
    if !ids.iter().all(|id| siblings.iter().any(|c| c.id == *id)) {
        return Err("only parts beside each other can go into a new one".to_owned());
    }
    let inside = take(screen, &ids);
    let new = insert(
        screen,
        parent,
        at,
        vec![PartDef::new(part).with("gap", 12.0)],
    )?;
    let new = *new.first().ok_or("nothing was made")?;
    if let Some(part) = get_mut(screen, new) {
        part.children = inside;
    }
    Ok(new)
}
