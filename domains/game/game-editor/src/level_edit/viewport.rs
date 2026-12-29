//! Mouse control of a 3D view onto the level: moving around, selecting and
//! dragging handles. It draws nothing and knows no toolkit, so Studio's window
//! and an agent use the same code.

use std::collections::BTreeSet;

use foundation::aabb::DAabb3;
use foundation::intersect::{DRay, dray_aabb};
use foundation::mat::DMat4;
use foundation::quat::DQuat;
use foundation::transform::{DTransform, Transform};
use foundation::vec::DVec3;
use live_link::level_document::WaterKind;
use viewport_tools::{
    Camera, Catch, Drag, Gizmo, Handle, Lens, Mode, Region, Shape, Snap, Up, View, into_object,
};

use super::paths::NewPath;
use super::{Brush, EditError, LevelEditor, Limb, Tool, wide};

mod held;

pub use held::{Drawing, PathMark, PathMarkKind};
use held::{Held, Hold};

/// What objects look like, which the level itself does not know.
pub trait Shapes {
    /// The box around an object in its own space, without its children.
    /// `None` for objects shown as an icon, such as lights and empty parents.
    fn bounds(&self, editor: &LevelEditor, id: u64) -> Option<DAabb3>;

    /// Where `ray`, in the object's own space, first hits it. The box is only
    /// a fair guess, so test the model's triangles if they are at hand.
    fn hit(&self, editor: &LevelEditor, id: u64, ray: DRay) -> Option<f64> {
        dray_aabb(ray, self.bounds(editor, id)?, f64::INFINITY)
    }

    /// The objects that a ray through the level could hit. Whoever knows where they are can leave
    /// out those that it goes past.
    fn along(&self, editor: &LevelEditor, _ray: DRay) -> Vec<u64> {
        editor.objects().collect()
    }

    /// The box around a model of the asset table in its own space, for
    /// objects that collide like a model without showing it.
    fn model_bounds(&self, _asset: &str) -> Option<DAabb3> {
        None
    }

    /// Where `ray`, in the space of a model of the asset table, first hits it.
    fn model_hit(&self, asset: &str, ray: DRay) -> Option<f64> {
        dray_aabb(ray, self.model_bounds(asset)?, f64::INFINITY)
    }

    /// The limbs of a model that can fall, at rest and in its own space.
    fn limbs(&self, _asset: &str) -> &[Limb] {
        &[]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Primary,
    Middle,
    Secondary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Keys {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// How far a press may slip and still count as a click, in pixels.
const SLIP: f64 = 4.0;
/// Half the size of an icon, in pixels.
const ICON: f64 = 12.0;
/// The least space shown around a framed object, in world units.
const SMALLEST_FRAME: f64 = 0.5;

enum Action {
    Orbit,
    Pan,
    Look,
    /// A click, until it slips and becomes a rectangle.
    Click {
        extend: bool,
    },
    Rectangle {
        to: [f64; 2],
        extend: bool,
    },
    Handle(Box<Drag>),
    Sculpt(BrushStroke),
    /// Has something in hand that is no object, such as a point of a path.
    Hold(Box<Hold>),
    /// Puts another point at the end of a path.
    Draw,
}

struct Press {
    button: Button,
    from: [f64; 2],
    last: [f64; 2],
    action: Action,
}

/// Something that somebody did in the view, once it is over.
#[derive(Debug, Clone, PartialEq)]
pub enum Deed {
    Chose,
    /// Objects with the handles, and where they were.
    Placed(Vec<(u64, Transform)>),
    Stroked(BrushStroke),
    LedLinkTo {
        id: u64,
    },
    InsertedPoint {
        id: u64,
        along: f64,
    },
    MovedPoints {
        id: u64,
        points: BTreeSet<usize>,
        by: DVec3,
    },
    RemovedPoints {
        id: u64,
        points: BTreeSet<usize>,
    },
    MovedBend {
        id: u64,
        point: usize,
        after: bool,
        to: DVec3,
        both: bool,
    },
    DrewPath {
        id: u64,
        kind: NewPath,
        through: [DVec3; 2],
    },
    Lengthened {
        id: u64,
        to: DVec3,
    },
    Closed {
        id: u64,
    },
}

/// What a brush did.
#[derive(Debug, Clone, PartialEq)]
pub struct BrushStroke {
    pub brush: Brush,
    pub tool: Tool,
    pub seed: u64,
    /// Where it was, and how many seconds it took to get there.
    pub through: Vec<([f64; 2], f64)>,
}

/// Another camera than that of the view, such as one of a cutscene.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Eye {
    pub at: DVec3,
    pub forward: DVec3,
    pub up: DVec3,
    /// Vertical field of view in radians.
    pub fov_y: f64,
}

/// Somebody moves the camera that a view looks through.
#[derive(Debug, Clone, Copy)]
struct Pilot {
    camera: Camera,
    gesture: u64,
    /// Whether it moved since this was last asked.
    news: bool,
    /// It was the wheel, which nobody lets go of.
    wheel: bool,
}

/// Apart from the gestures of the level and the tokens of the screens.
const FLIGHTS: u64 = 1 << 61;

/// One 3D view of a level.
pub struct Viewport {
    pub camera: Camera,
    /// Looks through this instead of `camera`.
    pub through: Option<Eye>,
    /// Whether the mouse may move what it looks through, see [`Self::take_flight`]. Otherwise it
    /// moves nothing then.
    pub pilots: bool,
    pilot: Option<Pilot>,
    flights: u64,
    pub gizmo: Gizmo,
    /// The steps to use while snapping.
    pub steps: Snap,
    /// Whether drags snap. Holding Ctrl turns it around.
    pub snapping: bool,
    /// What a selection rectangle catches.
    pub catch: Catch,
    /// The brush in hand. With one, the primary button shapes the ground
    /// instead of selecting.
    pub sculpt: Option<(Brush, Tool)>,
    size: [f64; 2],
    cursor: Option<[f64; 2]>,
    press: Option<Press>,
    hover: Option<Handle>,
    clicked: Option<[f64; 2]>,
    /// What has the handles instead of the selected object.
    held: Option<Held>,
    /// The path being drawn. With one, the primary button puts points onto what is under it.
    pub drawing: Option<Drawing>,
    deeds: Vec<Deed>,
}

impl Default for Viewport {
    fn default() -> Self {
        Self {
            camera: Camera::new(Up::Y),
            through: None,
            pilots: false,
            pilot: None,
            flights: 0,
            gizmo: Gizmo::default(),
            steps: Snap {
                distance: 0.5,
                angle: 15f64.to_radians(),
                scale: 0.1,
            },
            snapping: false,
            catch: Catch::Touching,
            sculpt: None,
            cursor: None,
            size: [1280.0, 720.0],
            press: None,
            hover: None,
            clicked: None,
            held: None,
            drawing: None,
            deeds: Vec::new(),
        }
    }
}

impl Viewport {
    /// Follow the size of the window, in pixels. Sizes below one pixel are
    /// ignored, as when the window is minimised.
    pub fn resize(&mut self, size: [f64; 2]) {
        if size.iter().all(|s| s.is_finite() && *s >= 1.0) {
            self.size = size;
        }
    }

    pub fn size(&self) -> [f64; 2] {
        self.size
    }

    /// `None` only if the camera has been given unusable values.
    pub fn view(&self) -> Option<View> {
        if let Some(eye) = &self.through {
            let lens = Lens::Perspective { fov_y: eye.fov_y };
            return View::look_at(eye.at, eye.at + eye.forward, eye.up, lens, self.size);
        }
        self.camera.view(self.size)
    }

    /// Where the handles are: on the selected object, or in the middle of
    /// several.
    pub fn target(&self, editor: &LevelEditor) -> Option<DTransform> {
        if let Some(at) = self.held_place(editor) {
            return Some(DTransform::new(at, DQuat::IDENTITY, DVec3::splat(1.0)));
        }
        let roots = editor.selected_roots();
        if let [only] = roots[..] {
            return editor.handle(only);
        }
        let places: Vec<DVec3> = (roots.iter())
            .filter_map(|&id| Some(editor.handle(id)?.translation))
            .collect();
        let sum = places.iter().fold(DVec3::ZERO, |sum, &at| sum + at);
        (!places.is_empty()).then(|| {
            DTransform::new(
                sum * (1.0 / places.len() as f64),
                DQuat::IDENTITY,
                DVec3::splat(1.0),
            )
        })
    }

    /// The handles to draw, in pixels.
    pub fn handles(&self, editor: &LevelEditor) -> Vec<Shape> {
        match (self.view(), self.target(editor)) {
            (Some(view), Some(target)) if self.sculpt.is_none() && self.drawing.is_none() => {
                self.gizmo_on(editor).shapes(&view, &target)
            }
            _ => Vec::new(),
        }
    }

    /// The handle to highlight: the one held, or else under the cursor.
    pub fn active_handle(&self) -> Option<Handle> {
        match &self.press {
            Some(Press {
                action: Action::Handle(drag),
                ..
            }) => Some(drag.handle()),
            Some(Press {
                action: Action::Hold(hold),
                ..
            }) => hold.handle(),
            Some(_) => None,
            None => self.hover,
        }
    }

    /// The selection rectangle being dragged.
    pub fn rectangle(&self) -> Option<Region> {
        match &self.press {
            Some(Press {
                from,
                action: Action::Rectangle { to, .. },
                ..
            }) => Some(Region::new(*from, *to)),
            _ => None,
        }
    }

    /// Where the brush would touch the ground, and a ring around it to draw.
    pub fn brush_ring(&self, editor: &LevelEditor) -> Option<(DVec3, Vec<DVec3>)> {
        const POINTS: u32 = 64;
        let (brush, _) = self.sculpt?;
        let at = editor.brush_under(self.view()?.ray(self.cursor?))?;
        let around = (0..POINTS).map(|i| {
            let turn = f64::from(i) / f64::from(POINTS) * std::f64::consts::TAU;
            [
                at.x + brush.radius * turn.cos(),
                at.z + brush.radius * turn.sin(),
            ]
        });
        Some((at, editor.ground_at(around)))
    }

    /// Whether the movement keys fly the camera now, through [`Camera::fly`].
    pub fn flying(&self) -> bool {
        matches!(
            self.press,
            Some(Press {
                action: Action::Look,
                ..
            })
        )
    }

    /// Gives somebody the camera that the view looks through. `false` if nobody may move it.
    fn board(&mut self, wheel: bool) -> bool {
        let Some(eye) = self.through else {
            self.pilot = None;
            return true;
        };
        if !self.pilots {
            return false;
        }
        // One turn of the wheel after another is one movement.
        let goes_on = |pilot: &Pilot| {
            let off = (pilot.camera.eye() - eye.at).length();
            wheel && pilot.wheel && off < 1e-3 * eye.at.length().max(1.0)
        };
        if !self.pilot.as_ref().is_some_and(goes_on) {
            self.flights += 1;
            let mut camera =
                Camera::standing(self.camera.up, eye.at, eye.forward, self.camera.distance());
            camera.fov_y = eye.fov_y;
            self.pilot = Some(Pilot {
                camera,
                gesture: FLIGHTS | self.flights,
                news: false,
                wheel,
            });
        }
        true
    }

    fn steer(&mut self, change: impl FnOnce(&mut Camera, [f64; 2])) {
        match &mut self.pilot {
            Some(pilot) if self.through.is_some() => {
                change(&mut pilot.camera, self.size);
                pilot.news = true;
            }
            _ => change(&mut self.camera, self.size),
        }
    }

    /// Move the camera by world units to the right, up towards the sky, and forward, as while it
    /// is [`Self::flying`].
    pub fn fly(&mut self, by: [f64; 3]) {
        if by != [0.0; 3] {
            self.steer(|camera, _| camera.fly(by));
        }
    }

    /// Where somebody moved the camera that the view looks through, if they did since this was
    /// last asked, and a number that is the same for everything that is one movement.
    pub fn take_flight(&mut self) -> Option<(Eye, u64)> {
        let through = self.through?;
        let pilot = self.pilot.as_mut()?;
        if !std::mem::take(&mut pilot.news) {
            return None;
        }
        let view = pilot.camera.view(self.size)?;
        let eye = Eye {
            at: view.eye(),
            forward: view.forward(),
            up: view.up(),
            ..through
        };
        Some((eye, pilot.gesture))
    }

    // --- Input -------------------------------------------------------------

    /// The primary button selects and drags handles, or orbits with Alt held.
    /// The middle button pans and the secondary one looks around. While one
    /// button is held, others do nothing. With a brush in hand, Shift turns
    /// its effect around and Ctrl smooths. Refused if there is no ground to
    /// shape.
    pub fn press(
        &mut self,
        editor: &mut LevelEditor,
        button: Button,
        cursor: [f64; 2],
        keys: Keys,
    ) -> Result<(), EditError> {
        self.cursor = Some(cursor);
        if self.press.is_some() {
            return Ok(());
        }
        let moves = !matches!(button, Button::Primary) || keys.alt;
        if moves && !self.board(false) {
            return Ok(());
        }
        let action = match button {
            Button::Middle => Action::Pan,
            Button::Secondary => Action::Look,
            Button::Primary if keys.alt => Action::Orbit,
            Button::Primary if let Some((brush, tool)) = self.sculpt => {
                let tool = held(tool, keys);
                editor.begin_stroke(brush, tool)?;
                Action::Sculpt(BrushStroke {
                    brush,
                    tool,
                    seed: editor.stroke_seed().unwrap_or(0),
                    through: Vec::new(),
                })
            }
            Button::Primary if self.drawing.is_some() => Action::Draw,
            Button::Primary => self.take_hold(editor, cursor, keys)?,
        };
        if !matches!(action, Action::Click { .. }) {
            self.clicked = None;
        }
        self.press = Some(Press {
            button,
            from: cursor,
            last: cursor,
            action,
        });
        Ok(())
    }

    /// Let time pass. A brush held down works on the ground, even while the
    /// mouse rests. Returns the ground that changed, as in
    /// [`LevelEditor::stroke_to`].
    pub fn tick(&mut self, editor: &mut LevelEditor, seconds: f64) -> Option<[[f64; 2]; 2]> {
        let view = self.view()?;
        let Some(Press {
            action: Action::Sculpt(stroke),
            last,
            ..
        }) = &mut self.press
        else {
            return None;
        };
        let at = editor.brush_under(view.ray(*last))?;
        // Numbers that somebody can read in a script: a millimetre and a tenth of a millisecond.
        let short = |value: f64, parts: f64| (value * parts).round() / parts;
        let at = [short(at.x, 1e3), short(at.z, 1e3)];
        let seconds = short(seconds, 1e4);
        if seconds > 0.0 {
            stroke.through.push((at, seconds));
        }
        editor.stroke_to(at, seconds)
    }

    fn grab(&self, editor: &LevelEditor, cursor: [f64; 2]) -> Option<Drag> {
        let (view, target) = (self.view()?, self.target(editor)?);
        let gizmo = self.gizmo_on(editor);
        let handle = gizmo.hit(&view, &target, cursor)?;
        gizmo.begin(&view, &target, handle, cursor)
    }

    /// The handles in use. What is no object can only be moved.
    fn gizmo_on(&self, editor: &LevelEditor) -> Gizmo {
        let mut gizmo = self.gizmo;
        if self.held_place(editor).is_some() {
            gizmo.mode = Mode::Move;
        }
        gizmo
    }

    /// Call this for every cursor event, with or without a button held.
    pub fn moved(&mut self, editor: &mut LevelEditor, cursor: [f64; 2], keys: Keys) {
        let view = self.view();
        self.cursor = Some(cursor);
        let Some(press) = &mut self.press else {
            self.hover = view
                .filter(|_| self.sculpt.is_none() && self.drawing.is_none())
                .zip(self.target(editor))
                .and_then(|(view, target)| self.gizmo_on(editor).hit(&view, &target, cursor));
            return;
        };
        let by = [cursor[0] - press.last[0], cursor[1] - press.last[1]];
        press.last = cursor;
        match &mut press.action {
            Action::Orbit => self.steer(|camera, _| camera.orbit(by)),
            Action::Pan => self.steer(|camera, size| camera.pan(by, size)),
            Action::Look => self.steer(|camera, _| camera.look(by)),
            Action::Click { extend } => {
                if apart(press.from, cursor) > SLIP {
                    press.action = Action::Rectangle {
                        to: cursor,
                        extend: *extend,
                    };
                }
            }
            Action::Rectangle { to, .. } => *to = cursor,
            Action::Sculpt(_) | Action::Draw => {}
            Action::Handle(drag) => {
                let snap = if self.snapping != keys.ctrl {
                    self.steps
                } else {
                    Snap::default()
                };
                if let Some(change) = view.and_then(|view| drag.update(&view, cursor, snap)) {
                    editor.drag_to(&change);
                }
            }
            Action::Hold(hold) => {
                let snap = if self.snapping != keys.ctrl {
                    self.steps
                } else {
                    Snap::default()
                };
                if let (Some(view), Some(held)) = (view, &self.held) {
                    hold.to(editor, held, &view, cursor, snap, keys);
                }
            }
        }
    }

    /// Letting go of the button that started an action finishes it.
    pub fn release(
        &mut self,
        editor: &mut LevelEditor,
        shapes: &impl Shapes,
        button: Button,
    ) -> Result<(), EditError> {
        let Some(press) = self.press.take_if(|press| press.button == button) else {
            return Ok(());
        };
        match press.action {
            Action::Orbit | Action::Pan | Action::Look => {}
            // It is in the level as it is dragged.
            Action::Hold(hold) => self.deeds.extend(hold.into_deed()),
            Action::Draw => return self.draw_at(editor, shapes, press.last),
            Action::Sculpt(stroke) => {
                editor.finish_stroke()?;
                if !stroke.through.is_empty() {
                    self.deeds.push(Deed::Stroked(stroke));
                }
            }
            Action::Click { extend } => {
                self.click(editor, shapes, press.from, extend);
                self.deeds.push(Deed::Chose);
            }
            Action::Rectangle { to, extend } => {
                let mut caught = self.caught(editor, shapes, Region::new(press.from, to));
                if extend {
                    caught.extend(editor.selection());
                }
                editor.select(caught);
                self.deeds.push(Deed::Chose);
            }
            Action::Handle(_) => {
                let before = editor.dragged();
                editor.finish_drag(match self.gizmo.mode {
                    Mode::Move => "Move",
                    Mode::Rotate => "Rotate",
                    Mode::Scale => "Scale",
                })?;
                if !before.is_empty() {
                    self.deeds.push(Deed::Placed(before));
                }
            }
        }
        Ok(())
    }

    /// What somebody has done since this was last asked. It is in the level already.
    pub fn take_deeds(&mut self) -> Vec<Deed> {
        std::mem::take(&mut self.deeds)
    }

    /// Give up the action in progress, for Escape or a lost window. A handle
    /// drag or a brush stroke is taken back.
    pub fn cancel(&mut self, editor: &mut LevelEditor) {
        match self.press.take().map(|press| press.action) {
            Some(Action::Handle(_)) => editor.cancel_drag(),
            Some(Action::Sculpt(_)) => editor.cancel_stroke(),
            Some(Action::Hold(hold)) => hold.take_back(editor),
            Some(Action::Orbit | Action::Pan | Action::Look) => {
                if let Some(pilot) = self.pilot.take().filter(|_| self.through.is_some()) {
                    editor.cancel_by_hand(pilot.gesture);
                }
            }
            _ => {}
        }
        self.hover = None;
    }

    /// Zoom by wheel steps towards the cursor. A handle being dragged holds
    /// the camera still.
    pub fn scroll(&mut self, steps: f64, cursor: [f64; 2]) {
        if !matches!(
            self.press,
            Some(Press {
                action: Action::Handle(_) | Action::Hold(_),
                ..
            })
        ) && self.board(true)
        {
            self.clicked = None;
            self.steer(|camera, size| camera.zoom(steps, cursor, size));
        }
    }

    /// Show the selection and all below it, or the whole level if nothing is
    /// selected. `false` if there is nothing to show.
    pub fn frame(&mut self, editor: &LevelEditor, shapes: &impl Shapes) -> bool {
        let chosen = editor.selection();
        let wanted = |id: u64| {
            chosen.is_empty()
                || std::iter::successors(Some(id), |&at| editor.parent(at))
                    .any(|at| chosen.contains(&at))
        };
        let all = (editor.objects().filter(|&id| wanted(id)))
            .map(|id| {
                let to_world = editor.world_matrix(id);
                let own = shapes.bounds(editor, id).map_or_else(
                    || DAabb3::from_points(&[to_world.cols[3].truncate()]),
                    |bounds| bounds.transform(to_world),
                );
                let own = own.union(DAabb3::from_points(&editor.path_points(id)));
                let water = editor.water(id);
                match water.map(|water| &water.kind) {
                    Some(WaterKind::Lake(size)) => {
                        let [x, z] = size.map(|side| f64::from(side) * 0.5);
                        let lake = DVec3::new(x, 0.0, z);
                        own.union(DAabb3::from_points(&[-lake, lake]).transform(to_world))
                    }
                    _ => own,
                }
            })
            .fold(DAabb3::EMPTY, DAabb3::union);
        // The ground goes with the whole level.
        let all = match &editor.level().terrain {
            Some(ground) if chosen.is_empty() => {
                let half = f64::from(ground.size) * 0.5;
                let corner = DVec3::new(half, 0.0, half);
                all.union(DAabb3::from_points(&[-corner, corner]))
            }
            _ => all,
        };
        if all.is_empty() || !all.is_finite() {
            return false;
        }
        let radius = all.extents().length().max(SMALLEST_FRAME);
        self.camera.frame(all.center(), radius, self.size);
        self.clicked = None;
        true
    }

    // --- Selecting ---------------------------------------------------------

    /// What lies under `cursor`, nearest first. Icons are drawn over models,
    /// so they come before them. What the ground hides is left out.
    pub fn under(&self, editor: &LevelEditor, shapes: &impl Shapes, cursor: [f64; 2]) -> Vec<u64> {
        let Some(view) = self.view() else {
            return Vec::new();
        };
        let ray = view.ray(cursor);
        let icons = editor.objects().filter_map(|id| {
            if shapes.bounds(editor, id).is_some() {
                return None;
            }
            let at = editor.world_matrix(id).cols[3].truncate();
            let icon = view.project(at)?;
            let near = (0..2).all(|axis| (icon[axis] - cursor[axis]).abs() <= ICON);
            near.then(|| (false, (at - ray.origin).dot(ray.dir), id))
        });
        let models = hits(editor, shapes, ray).map(|(t, id)| (true, t, id));
        let mut hits: Vec<(bool, f64, u64)> = icons.chain(models).collect();
        if let Some(ground) = editor.ground_under(ray) {
            // Things that lie on the ground count as in front of it.
            let far = (ground - ray.origin).length() * (1.0 + 1e-6) + 0.01;
            hits.retain(|&(_, t, _)| t <= far);
        }
        hits.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2)));
        hits.into_iter().map(|(.., id)| id).collect()
    }

    /// The nearest place on an object or the ground under `cursor`, or else on
    /// the plane at height zero.
    pub fn surface(
        &self,
        editor: &LevelEditor,
        shapes: &impl Shapes,
        cursor: [f64; 2],
    ) -> Option<DVec3> {
        let ray = self.view()?.ray(cursor);
        let ground = (editor.ground_under(ray)).map(|at| (at - ray.origin).length());
        let near = (hits(editor, shapes, ray).map(|(t, _)| t))
            .chain(ground)
            .min_by(f64::total_cmp);
        let plane = || Some(-ray.origin.y / ray.dir.y).filter(|t| t.is_finite() && *t > 0.0);
        near.or_else(plane).map(|t| ray.at(t))
    }

    /// A click takes the whole prefab copy first. Clicking again in the same
    /// place takes the part itself, then whatever lies behind.
    fn click(
        &mut self,
        editor: &mut LevelEditor,
        shapes: &impl Shapes,
        cursor: [f64; 2],
        extend: bool,
    ) {
        let again = (self.clicked.replace(cursor)).is_some_and(|last| apart(last, cursor) <= SLIP);
        let mut choices = Vec::new();
        for id in self.under(editor, shapes, cursor) {
            for id in editor.instance_of(id).into_iter().chain([id]) {
                if !choices.contains(&id) {
                    choices.push(id);
                }
            }
        }
        let Some(&first) = choices.first() else {
            if !extend {
                editor.select([]);
            }
            return;
        };
        if extend {
            editor.toggle_selected(first);
            return;
        }
        let now = (choices.iter())
            .position(|&id| again && editor.selection().iter().eq([&id]))
            .map_or(first, |at| choices[(at + 1) % choices.len()]);
        editor.select([now]);
    }

    /// The objects in a rectangle, prefab copies as a whole.
    fn caught(&self, editor: &LevelEditor, shapes: &impl Shapes, region: Region) -> BTreeSet<u64> {
        let Some(view) = self.view() else {
            return BTreeSet::new();
        };
        let within = |id: u64| {
            let to_world: DMat4 = editor.world_matrix(id);
            // An icon counts by its middle.
            let bounds = shapes
                .bounds(editor, id)
                .unwrap_or_else(|| DAabb3::from_points(&[DVec3::ZERO]));
            region.catches(&view, bounds, &to_world, self.catch)
        };
        let whole = |id: u64| editor.instance_of(id).unwrap_or(id);
        let mut caught = BTreeSet::new();
        let mut cut = BTreeSet::new();
        for id in editor.objects() {
            if within(id) {
                caught.insert(whole(id));
            } else {
                cut.insert(whole(id));
            }
        }
        if self.catch == Catch::Inside {
            // A copy is inside only if all its parts are.
            caught.retain(|id| !cut.contains(id));
        }
        caught
    }
}

/// The models that `ray` meets, and how far away.
/// What a path put into the level counts as the object with the path.
fn hits(editor: &LevelEditor, shapes: &impl Shapes, ray: DRay) -> impl Iterator<Item = (f64, u64)> {
    let own = shapes.along(editor, ray).into_iter().filter_map(move |id| {
        shapes.bounds(editor, id)?;
        let ray = into_object(ray, &editor.world_matrix(id))?;
        Some((shapes.hit(editor, id, ray)?, id))
    });
    let laid = editor.laid().things.iter().filter_map(move |thing| {
        let ray = into_object(ray, &wide(thing.at).to_mat4())?;
        let hit = shapes.model_hit(thing.model.as_ref()?, ray)?;
        editor.exists(thing.owner).then_some((hit, thing.owner))
    });
    own.chain(laid)
}

/// The brush's tool with these keys held.
fn held(tool: Tool, keys: Keys) -> Tool {
    match tool {
        Tool::Paint { .. } | Tool::Blend { .. } if keys.ctrl => Tool::Blend { rate: 4.0 },
        Tool::Paint { layer, rate, .. } if keys.shift => Tool::Paint {
            layer,
            rate,
            amount: 0.0,
        },
        Tool::Hole { open } => Tool::Hole {
            open: open != keys.shift,
        },
        Tool::Clear { plant, grow } => Tool::Clear {
            plant,
            grow: grow != keys.shift,
        },
        _ if keys.ctrl => Tool::Smooth { rate: 4.0 },
        Tool::Raise { rate } if keys.shift => Tool::Raise { rate: -rate },
        Tool::Noise { rate, size } if keys.shift => Tool::Noise { rate: -rate, size },
        tool => tool,
    }
}

fn apart(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}
