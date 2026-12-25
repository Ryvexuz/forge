//! The cutscene that an object plays, and who takes part in it.

use live_link::level_document::{AssetKind, Sequence};
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::Rows;

use super::values::named;
use super::{Work, asset_path, from_zero};

/// What a role says that is given to no object.
const NOBODY: &str = "Nobody";

/// Which cutscene. Another one keeps the objects of the roles.
pub(super) fn file(rows: &mut Rows<'_, '_>, work: &mut Work<'_>, name: &str) {
    work.file(
        rows,
        name,
        AssetKind::Sequence,
        |parts| Some(&parts.sequence.as_ref()?.asset),
        |parts, asset| match (asset, &mut parts.sequence) {
            (Some(asset), Some(sequence)) => sequence.asset = asset,
            (Some(asset), none) => *none = Some(Sequence::new(asset)),
            (None, sequence) => *sequence = None,
        },
    );
}

pub(super) fn sequence(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    file(rows, work, "Cutscene file");
    work.toggle(rows, "Starts by itself", |c| {
        Some(&mut c.sequence.as_mut()?.start)
    });
    let speed = from_zero(NumberSpec::default());
    work.number(rows, "Speed", speed, Some(1.0), |c| {
        Some(&mut c.sequence.as_mut()?.speed)
    });
    roles(rows, work);
}

/// An object for each role, by its name. Cutscenes that are not all the same have no common roles.
fn roles(rows: &mut Rows<'_, '_>, work: &mut Work<'_>) {
    let shown = work.values(|c| Some(c.sequence.as_ref()?.asset.clone()));
    let Some(first) = shown.first() else {
        return;
    };
    if shown.iter().any(|other| other != first) {
        return;
    }
    let path = asset_path(work.session.editor.level(), first);
    let mut cast = work.casts.of(work.session, &path).roles.clone();
    // The file may have been changed since, so what is left over shows too.
    for given in work.values(|c| Some(c.sequence.as_ref()?.roles.clone())) {
        for role in given.into_keys() {
            if cast.iter().all(|(known, _)| *known != role) {
                cast.push((role, None));
            }
        }
    }
    for (role, spawn) in cast {
        let nobody = match &spawn {
            Some(prefab) => format!("New {prefab}"),
            None => NOBODY.to_owned(),
        };
        let editor = &work.session.editor;
        let mut names = work.values(|c| {
            let who = c.sequence.as_ref()?.roles.get(&role);
            Some(match who {
                Some(id) => editor.name(*id).unwrap_or("Nothing").to_owned(),
                None => nobody.clone(),
            })
        });
        let edit = rows.whole_text(&role, &mut names);
        if !edit.any() {
            continue;
        }
        let wanted = match names.first().map(|name| name.trim()) {
            None | Some("") => None,
            Some(name) if name.eq_ignore_ascii_case(&nobody) => None,
            Some(name) => match named(editor, name) {
                Ok(id) => Some(id),
                Err(problem) => {
                    work.steps.problem = Some(problem);
                    continue;
                }
            },
        };
        work.apply(&role, edit, |_, parts| {
            if let Some(sequence) = &mut parts.sequence {
                match wanted {
                    Some(id) => sequence.roles.insert(role.clone(), id),
                    None => sequence.roles.remove(&role),
                };
            }
        });
    }
}
