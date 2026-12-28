//! Handles of what is no object by itself: the far end of a link, and the points of a path and the
//! handles next to them. And drawing a path from place to place.

use std::collections::BTreeSet;

use foundation::quat::DQuat;
use foundation::transform::DTransform;
use foundation::vec::DVec3;
use live_link::level_document::Path;
use viewport_tools::{Drag, Handle, Snap, View};

use super::super::navigation::TOKENS;
use super::super::paths::NewPath;
use super::super::{EditError, LevelEditor};
use super::{Action, Deed, ICON, Keys, SLIP, Shapes, Viewport, apart};

/// Points of a path have to be so many pixels apart to show a mark between them.
const ROOM: f64 = 48.0;
/// A point that is no further from the ground than this many metres stays as far from it when it is
/// pulled along.
const ON_GROUND: f64 = 0.5;

/// What has the handles instead of the only selected object.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Held {
    /// The far end of a link.
    LinkEnd(u64),
    /// Points of a path. The handles are on the one that was taken last.
    Points {
        id: u64,
        points: BTreeSet<usize>,
        last: usize,
    },
    /// The handle before or after a point.
    Bend { id: u64, point: usize, after: bool },
}

/// How something is moved that is pulled along by itself.
#[derive(Debug, Clone, Copy)]
enum Slide {
    /// It stays at its height.
    Level,
    /// It stays so many metres above the ground.
    Ground(f64),
}

/// A drag of what is held.
pub(super) struct Hold {
    /// Where it was when it was taken hold of.
    from: DVec3,
    /// The handle in use. Without one it follows the mouse.
    drag: Option<Drag>,
    slide: Slide,
    pressed: [f64; 2],
    /// Whether the mouse has gone further than a click.
    slipped: bool,
    /// The path as it was.
    before: Option<Path>,
    /// Makes one step of all of the drag.
    token: u64,
    /// What it has done so far.
    deed: Option<Deed>,
}

/// A path that is being drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct Drawing {
    pub kind: NewPath,
    /// The path that is there so far.
    pub path: Option<u64>,
    /// Its first place, while there is no second one.
    pub first: Option<DVec3>,
}

impl Drawing {
    pub fn new(kind: NewPath) -> Self {
        Self {
            kind,
            path: None,
            first: None,
        }
    }

    /// Goes on with a path from its end.
    pub fn onwards(path: u64) -> Self {
        Self {
            path: Some(path),
            ..Self::new(NewPath::Plain)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathMarkKind {
    Point,
    /// Between two points, where another one can be put.
    Between,
    /// The handle next to a point.
    Bend,
}

/// Something to take hold of on the selected path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathMark {
    pub kind: PathMarkKind,
    /// In pixels.
    pub at: [f64; 2],
    pub held: bool,
    pub place: DVec3,
}

/// What a mark stands for.
#[derive(Debug, Clone, Copy)]
enum Grip {
    Point(usize),
    /// Metres along the path.
    Between(f64),
    Bend(usize, bool),
}

impl Hold {
    pub fn handle(&self) -> Option<Handle> {
        self.drag.as_ref().map(Drag::handle)
    }

    pub fn into_deed(self) -> Option<Deed> {
        self.deed
    }

    pub fn take_back(&self, editor: &mut LevelEditor) {
        editor.take_back(self.token);
    }

    /// Where the mouse has pulled it.
    fn place(
        &mut self,
        editor: &LevelEditor,
        view: &View,
        cursor: [f64; 2],
        snap: Snap,
    ) -> Option<DVec3> {
        if let Some(drag) = &mut self.drag {
            let start = DTransform::new(self.from, DQuat::IDENTITY, DVec3::splat(1.0));
            let change = drag.update(view, cursor, snap)?;
            return Some(change.apply(start).translation);
        }
        self.slipped |= apart(self.pressed, cursor) > SLIP;
        if !self.slipped {
            return None;
        }
        let ray = view.ray(cursor);
        let mut to = match self.slide {
            Slide::Ground(above) => editor.stored_ground_under(ray)? + DVec3::Y * above,
            Slide::Level => {
                let far = (self.from.y - ray.origin.y) / ray.dir.y;
                ray.at(Some(far).filter(|far| far.is_finite() && *far > 0.0)?)
            }
        };
        if snap.distance > 0.0 {
            let step = |v: f64| (v / snap.distance).round() * snap.distance;
            (to.x, to.z) = (step(to.x), step(to.z));
            if let Slide::Ground(above) = self.slide {
                let ground = editor.stored_ground_at([[to.x, to.z]]);
                to.y = ground.first().map_or(to.y, |ground| ground.y + above);
            }
        }
        Some(to)
    }

    pub fn to(
        &mut self,
        editor: &mut LevelEditor,
        held: &Held,
        view: &View,
        cursor: [f64; 2],
        snap: Snap,
        keys: Keys,
    ) {
        let Some(to) = self.place(editor, view, cursor, snap) else {
            return;
        };
        let token = self.token;
        let done = match held {
            Held::LinkEnd(id) => {
                let done = editor.set_link_end(*id, to, token);
                done.map(|()| Deed::LedLinkTo { id: *id })
            }
            Held::Points { id, points, .. } => {
                let Some(before) = &self.before else {
                    return;
                };
                let by = to - self.from;
                let done = editor.move_path_points(*id, points, before, by, token);
                let (id, points) = (*id, points.clone());
                done.map(|()| Deed::MovedPoints { id, points, by })
            }
            Held::Bend { id, point, after } => {
                let Some(before) = &self.before else {
                    return;
                };
                let (id, point, after, both) = (*id, *point, *after, !keys.shift);
                let done = editor.set_path_handle(id, (point, after), before, to, both, token);
                done.map(|()| Deed::MovedBend {
                    id,
                    point,
                    after,
                    to,
                    both,
                })
            }
        };
        // A refused place leaves it where it was.
        if let Ok(deed) = done {
            self.deed = Some(deed);
        }
    }
}

impl Viewport {
    /// Where the handles are of what is held, while its object alone is selected.
    pub(super) fn held_place(&self, editor: &LevelEditor) -> Option<DVec3> {
        let held = self.held.as_ref()?;
        let (Held::LinkEnd(id) | Held::Points { id, .. } | Held::Bend { id, .. }) = held;
        editor.selection().iter().eq([id]).then_some(())?;
        match *held {
            Held::LinkEnd(id) => editor.link_end(id),
            Held::Points { id, last, .. } => editor.path_points(id).get(last).copied(),
            Held::Bend { id, point, after } => {
                Some(editor.path_handles(id, point)?[usize::from(after)])
            }
        }
    }

    /// The points of the selected path that are held.
    pub fn held_points(&self, editor: &LevelEditor) -> Option<(u64, &BTreeSet<usize>)> {
        self.held_place(editor)?;
        match self.held.as_ref()? {
            Held::Points { id, points, .. } => Some((*id, points)),
            _ => None,
        }
    }

    /// Take hold of points of the selected path, and of nothing without any.
    pub fn hold_points(&mut self, id: u64, points: BTreeSet<usize>) {
        self.held = points
            .last()
            .copied()
            .map(|last| Held::Points { id, points, last });
    }

    /// Take away the points that are held. `false` if there are none.
    pub fn remove_held_points(&mut self, editor: &mut LevelEditor) -> Result<bool, EditError> {
        let Some((id, points)) = self.held_points(editor) else {
            return Ok(false);
        };
        let points = points.clone();
        editor.remove_path_points(id, &points)?;
        self.held = None;
        self.deeds.push(Deed::RemovedPoints { id, points });
        Ok(true)
    }

    /// What Escape does: ends the action in progress, or else puts down what is in hand.
    pub fn escape(&mut self, editor: &mut LevelEditor) {
        if self.press.is_some() {
            self.cancel(editor);
        } else if self.drawing.take().is_none() {
            self.held = None;
        }
    }

    /// The only selected object, while nothing else is done with the mouse.
    fn only(&self, editor: &LevelEditor) -> Option<u64> {
        let mut chosen = editor.selection().iter();
        let (&id, None) = (chosen.next()?, chosen.next()) else {
            return None;
        };
        (self.sculpt.is_none() && self.drawing.is_none()).then_some(id)
    }

    /// What a press of the primary button takes hold of: a handle, the far end of a link, something
    /// of a path, or nothing yet.
    pub(super) fn take_hold(
        &mut self,
        editor: &mut LevelEditor,
        cursor: [f64; 2],
        keys: Keys,
    ) -> Result<Action, EditError> {
        // At what is held its handles come first. Everywhere else the marks do: an arrow is long
        // enough to be taken beside them, and those of an object are often where its path begins.
        if let Some(from) = self.held_place(editor)
            && !self.beside_held(editor, from, cursor)
            && let Some(drag) = self.grab(editor, cursor)
        {
            return Ok(self.hold(editor, from, Some(drag), cursor));
        }
        if let Some(from) = self.take_mark(editor, cursor, keys)? {
            return Ok(self.hold(editor, from, None, cursor));
        }
        if self.held_place(editor).is_none()
            && let Some(drag) = self.grab(editor, cursor)
            && editor.begin_drag()
        {
            return Ok(Action::Handle(Box::new(drag)));
        }
        self.held = None;
        Ok(Action::Click {
            extend: keys.shift || keys.ctrl,
        })
    }

    fn hold(
        &self,
        editor: &LevelEditor,
        from: DVec3,
        drag: Option<Drag>,
        pressed: [f64; 2],
    ) -> Action {
        let ground = editor.stored_ground_at([[from.x, from.z]]);
        let above = ground.first().map(|ground| from.y - ground.y);
        let above = above.filter(|above| above.abs() <= ON_GROUND);
        let before = match &self.held {
            Some(Held::Points { id, .. } | Held::Bend { id, .. }) => editor.path(*id).cloned(),
            _ => None,
        };
        Action::Hold(Box::new(Hold {
            from,
            drag,
            slide: above.map_or(Slide::Level, Slide::Ground),
            pressed,
            slipped: false,
            before,
            // Apart from the tokens of the drags before, as the revision counts up.
            token: TOKENS | editor.revision(),
            deed: None,
        }))
    }

    /// Whether the mouse is on a mark of the path, and not on what is held.
    fn beside_held(&self, editor: &LevelEditor, held: DVec3, cursor: [f64; 2]) -> bool {
        let near = |at: [f64; 2]| apart(at, cursor) <= ICON;
        let here = self.view().and_then(|view| view.project(held));
        let marks = self.path_marks(editor);
        !here.is_some_and(near) && marks.iter().any(|mark| near(mark.at))
    }

    /// Takes hold of the mark under the mouse, and says where it is in the level.
    fn take_mark(
        &mut self,
        editor: &mut LevelEditor,
        cursor: [f64; 2],
        keys: Keys,
    ) -> Result<Option<DVec3>, EditError> {
        if let Some((id, at)) = self.link_end_at(editor)
            && apart(at, cursor) <= ICON
        {
            self.held = Some(Held::LinkEnd(id));
            return Ok(self.held_place(editor));
        }
        let Some(id) = self.only(editor) else {
            return Ok(None);
        };
        // Handles are drawn over points, and points over what is between them.
        let rank = |grip: &Grip| match grip {
            Grip::Bend(..) => 0,
            Grip::Point(_) => 1,
            Grip::Between(_) => 2,
        };
        let marks = self.grips(editor, id).into_iter();
        let near = marks.filter(|(_, mark)| apart(mark.at, cursor) <= ICON);
        let near = near.min_by(|(a, a_mark), (b, b_mark)| {
            let far = |mark: &PathMark| apart(mark.at, cursor);
            (rank(a).cmp(&rank(b))).then(far(a_mark).total_cmp(&far(b_mark)))
        });
        let Some((grip, _)) = near else {
            return Ok(None);
        };
        self.held = Some(match grip {
            Grip::Bend(point, after) => Held::Bend { id, point, after },
            Grip::Between(along) => {
                let point = editor.insert_path_point(id, along)?;
                self.deeds.push(Deed::InsertedPoint { id, along });
                Held::Points {
                    id,
                    points: [point].into(),
                    last: point,
                }
            }
            Grip::Point(point) => {
                let mut points = match self.held_points(editor) {
                    Some((_, points)) if keys.shift || points.contains(&point) => points.clone(),
                    _ => BTreeSet::new(),
                };
                points.insert(point);
                Held::Points {
                    id,
                    points,
                    last: point,
                }
            }
        });
        Ok(self.held_place(editor))
    }

    /// Everything of a path that can be taken hold of, and where it shows.
    fn grips(&self, editor: &LevelEditor, id: u64) -> Vec<(Grip, PathMark)> {
        let Some(view) = self.view().filter(|_| editor.path(id).is_some()) else {
            return Vec::new();
        };
        let held = self
            .held
            .as_ref()
            .filter(|_| self.held_place(editor).is_some());
        let mark = |kind, place: DVec3, held| {
            let at = view.project(place)?;
            Some(PathMark {
                kind,
                at,
                held,
                place,
            })
        };
        let mut all = Vec::new();
        let points = editor.path_points(id);
        let places: Vec<Option<[f64; 2]>> = points.iter().map(|&at| view.project(at)).collect();
        for (index, (along, place)) in editor.path_middles(id).into_iter().enumerate() {
            let next = (index + 1) % places.len();
            let roomy = match (places[index], places[next]) {
                (Some(a), Some(b)) => apart(a, b) >= ROOM,
                _ => true,
            };
            if roomy && let Some(mark) = mark(PathMarkKind::Between, place, false) {
                all.push((Grip::Between(along), mark));
            }
        }
        for (index, &place) in points.iter().enumerate() {
            let taken =
                matches!(held, Some(Held::Points { points, .. }) if points.contains(&index));
            let mark = mark(PathMarkKind::Point, place, taken);
            all.extend(mark.map(|mark| (Grip::Point(index), mark)));
        }
        let bends = match held {
            Some(Held::Points { points, .. }) => points.clone(),
            Some(Held::Bend { point, .. }) => [*point].into(),
            _ => BTreeSet::new(),
        };
        for point in bends {
            let Some(places) = editor.path_handles(id, point) else {
                continue;
            };
            for (after, place) in [false, true].into_iter().zip(places) {
                let taken = matches!(
                    held,
                    Some(Held::Bend { point: p, after: a, .. }) if (*p, *a) == (point, after)
                );
                let mark = mark(PathMarkKind::Bend, place, taken);
                all.extend(mark.map(|mark| (Grip::Bend(point, after), mark)));
            }
        }
        all
    }

    /// What of the selected path can be taken hold of, to draw it.
    pub fn path_marks(&self, editor: &LevelEditor) -> Vec<PathMark> {
        let Some(id) = self.only(editor) else {
            return Vec::new();
        };
        let marks = self.grips(editor, id).into_iter();
        marks.map(|(_, mark)| mark).collect()
    }

    /// The lines from the points that are held to the handles next to them.
    pub fn bend_lines(&self, editor: &LevelEditor) -> Vec<[DVec3; 2]> {
        let Some(id) = self.only(editor) else {
            return Vec::new();
        };
        let points = editor.path_points(id);
        let bends = self.grips(editor, id).into_iter();
        bends
            .filter_map(|(grip, mark)| match grip {
                Grip::Bend(point, _) => Some([*points.get(point)?, mark.place]),
                _ => None,
            })
            .collect()
    }

    /// Where the far end of the only selected link shows.
    fn link_end_at(&self, editor: &LevelEditor) -> Option<(u64, [f64; 2])> {
        let id = self.only(editor)?;
        Some((id, self.view()?.project(editor.link_end(id)?)?))
    }

    /// Where to draw the handle at the far end of the selected link, in pixels, and whether
    /// it has the handles that move it.
    pub fn link_end_mark(&self, editor: &LevelEditor) -> Option<([f64; 2], bool)> {
        let (id, at) = self.link_end_at(editor)?;
        Some((at, self.held == Some(Held::LinkEnd(id))))
    }

    // --- Drawing a path ----------------------------------------------------

    /// The place under the mouse that a point of the path would get.
    fn drawn_place(
        &self,
        editor: &LevelEditor,
        shapes: &impl Shapes,
        cursor: [f64; 2],
    ) -> Option<DVec3> {
        let mut at = self.surface(editor, shapes, cursor)?;
        if self.snapping {
            let step = |v: f64| (v / self.steps.distance).round() * self.steps.distance;
            (at.x, at.z) = (step(at.x), step(at.z));
        }
        Some(at)
    }

    /// Puts the next point of a path where the mouse is. On the first one it closes the path and
    /// ends.
    pub(super) fn draw_at(
        &mut self,
        editor: &mut LevelEditor,
        shapes: &impl Shapes,
        cursor: [f64; 2],
    ) -> Result<(), EditError> {
        let Some(to) = self.drawn_place(editor, shapes, cursor) else {
            return Ok(());
        };
        let view = self.view();
        let Some(drawing) = &mut self.drawing else {
            return Ok(());
        };
        // Undo may have taken it away.
        let there = drawing.path.filter(|&id| editor.path(id).is_some());
        if let Some(id) = there {
            let points = editor.path_points(id);
            let first = points.first().and_then(|&first| view?.project(first));
            if points.len() > 2 && first.is_some_and(|first| apart(first, cursor) <= ICON) {
                self.drawing = None;
                editor.close_path(id, true)?;
                self.deeds.push(Deed::Closed { id });
                return Ok(());
            }
            editor.lengthen_path(id, to)?;
            self.deeds.push(Deed::Lengthened { id, to });
            return Ok(());
        }
        match drawing.first {
            // A second click on the same place is no path.
            Some(first) if (to - first).length() < 0.01 => {}
            Some(first) => {
                let (kind, through) = (drawing.kind, [first, to]);
                let id = editor.add_path(kind, &through)?;
                drawing.path = Some(id);
                drawing.first = None;
                self.deeds.push(Deed::DrewPath { id, kind, through });
            }
            None => {
                drawing.path = None;
                drawing.first = Some(to);
            }
        }
        Ok(())
    }

    /// The line from the end of the path being drawn to where the next point would come, or a mark
    /// for its first one.
    pub fn draft(&self, editor: &LevelEditor, shapes: &impl Shapes) -> Option<[DVec3; 2]> {
        let drawing = self.drawing.as_ref()?;
        let to = self.drawn_place(editor, shapes, self.cursor?)?;
        let last = drawing.path.and_then(|id| editor.path_points(id).pop());
        Some([last.or(drawing.first).unwrap_or(to), to])
    }
}
