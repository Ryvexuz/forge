//! Direct manipulation for 3D views: a camera to move around with, picking
//! by cursor or rectangle, and handles that move, rotate and scale. Nothing
//! here draws or reads input. A view passes in the cursor and draws the
//! returned lines with its own renderer, so every studio behaves the same.

mod camera;
mod gizmo;
mod region;
mod view;

pub use camera::{Camera, Side, Up};
pub use gizmo::{Axis, Change, Drag, Gizmo, Handle, Mode, Shape, Snap, Space};
pub use region::{Catch, Region};
pub use view::{Lens, View, into_object, pick};
