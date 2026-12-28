//! Commands for paths, and with them for roads and rivers.
//!
//! Points are counted from 1, as in the lists of scripts.

use std::collections::BTreeSet;

use foundation::vec::DVec3;
use live_link::level_document::Bend;
use reflect::command::{Commands, Effect};
use reflect::reflect;

use super::{Desk, command, meant_one, shown};
use crate::level_edit::{LevelEditor, NewPath};

const THIS: &str = "The object with the path. Without it, the one that is chosen.";
const WHICH: &str = "The first is 1. Without it, all.";

reflect! {
    pub enum Kind { Plain, Road, River }
}

reflect! {
    pub enum How { Smooth, Corner, Handles }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Create {
        #[reflect(default = Kind::Plain)]
        kind: Kind,
        #[reflect(unit = "m", help = "Places in the level, two or more.")]
        through: Vec<[f64; 3]>,
        #[reflect(default = false, help = "The points lie on the ground, whatever their heights.")]
        on_ground: bool,
        #[reflect(default = false, help = "The last point leads back to the first.")]
        closed: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct This {
        #[reflect(unit = "object")]
        id: u64,
        #[reflect(help = "How many points it has.")]
        points: u64,
        #[reflect(unit = "m")]
        length: f64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Lengthen {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>,
        #[reflect(unit = "m", help = "A place in the level.")]
        to: [f64; 3]
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Insert {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>,
        #[reflect(unit = "m", min = 0.0, help = "From the beginning, along the path.")]
        along: f64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Inserted {
        #[reflect(unit = "object")]
        id: u64,
        #[reflect(help = "Which one the new point is. The first is 1.")]
        point: u64
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Points {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>,
        #[reflect(min = 1.0, help = WHICH)]
        points: Option<Vec<u64>>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Move {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>,
        #[reflect(min = 1.0, help = WHICH)]
        points: Option<Vec<u64>>,
        #[reflect(unit = "m", help = "Along the axes of the level.")]
        by: [f64; 3]
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct SetBend {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>,
        #[reflect(min = 1.0, help = WHICH)]
        points: Option<Vec<u64>>,
        #[reflect(help = "Smoothly, straight to it and on, or with handles that begin where they \
                          leave the path as it is.")]
        how: How
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct SetHandle {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>,
        #[reflect(min = 1.0, help = "The point, which has handles. The first is 1.")]
        point: u64,
        #[reflect(default = true, help = "The handle behind the point, and not the one before it.")]
        after: bool,
        #[reflect(unit = "m", help = "A place in the level.")]
        to: [f64; 3],
        #[reflect(default = true, help = "The other handle turns along, so that there is no corner.")]
        both: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Close {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>,
        #[reflect(default = true)]
        closed: bool
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct One {
        #[reflect(unit = "object", help = THIS)]
        id: Option<u64>
    }
}

fn about(editor: &LevelEditor, id: u64) -> This {
    This {
        id,
        points: editor.path(id).map_or(0, |path| path.points.len()) as u64,
        length: editor.way(id).map_or(0.0, |way| way.length()),
    }
}

/// The points that are meant, counted from 0.
fn points(
    editor: &LevelEditor,
    id: u64,
    named: Option<Vec<u64>>,
) -> Result<BTreeSet<usize>, String> {
    let path = editor.path(id);
    let path = path.ok_or_else(|| format!("object {id} has no path"))?;
    let count = path.points.len() as u64;
    let Some(named) = named else {
        return Ok((0..path.points.len()).collect());
    };
    if let Some(point) = named.iter().find(|&&point| point == 0 || point > count) {
        return Err(format!("there is no point {point}; the path has {count}"));
    }
    Ok(named.into_iter().map(|point| point as usize - 1).collect())
}

fn create<D: Desk>(desk: &mut D, new: Create) -> Result<This, String> {
    let kind = match new.kind {
        Kind::Plain => NewPath::Plain,
        Kind::Road => NewPath::Road,
        Kind::River => NewPath::River,
    };
    if new.through.len() < 2 {
        return Err("a path needs two places or more".to_owned());
    }
    let editor = &mut desk.session_mut().editor;
    let mut through: Vec<DVec3> = new.through.into_iter().map(DVec3::from_array).collect();
    if new.on_ground {
        if editor.level().terrain.is_none() {
            return Err("the level has no ground".to_owned());
        }
        through = editor.stored_ground_at(through.iter().map(|at| [at.x, at.z]));
    }
    let id = editor.add_path(kind, &through).map_err(shown)?;
    if new.closed {
        editor.close_path(id, true).map_err(shown)?;
    }
    Ok(about(editor, id))
}

/// What a command does to the path of an object, and what became of it.
fn on_path<D: Desk>(
    desk: &mut D,
    id: Option<u64>,
    work: impl FnOnce(&mut LevelEditor, u64) -> Result<(), String>,
) -> Result<This, String> {
    let editor = &mut desk.session_mut().editor;
    let id = meant_one(editor, id)?;
    work(editor, id)?;
    Ok(about(editor, id))
}

pub(super) fn add<D: Desk + 'static>(all: &mut Commands<D>) {
    use Effect::{Changes, Looks};
    let help = "Draws a path, a road or a river through places.";
    all.add(command(("path.create", "Draw Path", help), Changes, create));
    let lengthen = |desk: &mut D, what: Lengthen| {
        on_path(desk, what.id, |editor, id| {
            let to = DVec3::from_array(what.to);
            editor.lengthen_path(id, to).map_err(shown)
        })
    };
    let help = "Leads a path on to a place, from its end.";
    all.add(command(
        ("path.lengthen", "Add Point", help),
        Changes,
        lengthen,
    ));
    let insert = |desk: &mut D, what: Insert| {
        let editor = &mut desk.session_mut().editor;
        let id = meant_one(editor, what.id)?;
        let point = editor.insert_path_point(id, what.along).map_err(shown)?;
        let point = point as u64 + 1;
        Ok(Inserted { id, point })
    };
    let help = "Puts a point on a path, where it goes already.";
    all.add(command(
        ("path.insert", "Insert Point", help),
        Changes,
        insert,
    ));
    let remove = |desk: &mut D, what: Points| {
        on_path(desk, what.id, |editor, id| {
            let points = points(editor, id, what.points)?;
            editor.remove_path_points(id, &points).map_err(shown)
        })
    };
    let help = "Takes points out of a path.";
    all.add(command(
        ("path.remove_points", "Remove Points", help),
        Changes,
        remove,
    ));
    let shift = |desk: &mut D, what: Move| {
        on_path(desk, what.id, |editor, id| {
            let points = points(editor, id, what.points)?;
            let start = editor.path(id).cloned().unwrap_or_default();
            let by = DVec3::from_array(what.by);
            let done = editor.move_path_points(id, &points, &start, by, 0);
            done.map_err(shown)
        })
    };
    let help = "Moves points of a path.";
    all.add(command(
        ("path.move_points", "Move Points", help),
        Changes,
        shift,
    ));
    let bend = |desk: &mut D, what: SetBend| {
        on_path(desk, what.id, |editor, id| {
            let points = points(editor, id, what.points)?;
            let bend = match what.how {
                How::Smooth => Bend::Smooth,
                How::Corner => Bend::Corner,
                How::Handles => Bend::Handles {
                    before: [0.0; 3],
                    after: [0.0; 3],
                },
            };
            editor.bend_path(id, &points, bend, None).map_err(shown)
        })
    };
    let help = "Says how a path goes through points.";
    all.add(command(("path.bend", "Bend Path", help), Changes, bend));
    let set_handle = |desk: &mut D, what: SetHandle| {
        on_path(desk, what.id, |editor, id| {
            points(editor, id, Some(vec![what.point]))?;
            let point = what.point as usize - 1;
            let bend = editor.path(id).map(|path| path.points[point].bend);
            if !matches!(bend, Some(Bend::Handles { .. })) {
                return Err(format!(
                    "point {} has no handles; `path.bend` gives it some",
                    what.point
                ));
            }
            let to = DVec3::from_array(what.to);
            let start = editor.path(id).cloned().unwrap_or_default();
            let done = editor.set_path_handle(id, (point, what.after), &start, to, what.both, 0);
            done.map_err(shown)
        })
    };
    let help = "Puts a handle of a point somewhere, which bends the path there.";
    all.add(command(
        ("path.set_handle", "Set Path Handle", help),
        Changes,
        set_handle,
    ));
    let close = |desk: &mut D, what: Close| {
        on_path(desk, what.id, |editor, id| {
            editor.close_path(id, what.closed).map_err(shown)
        })
    };
    let help = "Lets the last point of a path lead back to the first, or not.";
    all.add(command(("path.close", "Close Path", help), Changes, close));
    let turn = |desk: &mut D, what: One| {
        on_path(desk, what.id, |editor, id| {
            editor.turn_path_around(id).map_err(shown)
        })
    };
    let help = "Lets a path begin where it ended.";
    all.add(command(
        ("path.turn_around", "Turn Path Around", help),
        Changes,
        turn,
    ));
    let drop = |desk: &mut D, what: Points| {
        on_path(desk, what.id, |editor, id| {
            let points = points(editor, id, what.points)?;
            editor.drop_path_points(id, &points).map_err(shown)
        })
    };
    let help = "Puts points of a path on the ground, as it is without roads.";
    all.add(command(
        ("path.drop_points", "Put Points on Ground", help),
        Changes,
        drop,
    ));
    let read = |desk: &mut D, what: One| on_path(desk, what.id, |_, _| Ok(()));
    let help =
        "Says how long a path is and how many points it has. `object.read` tells the points.";
    all.add(command(("path.read", "Measure Path", help), Looks, read));
}
