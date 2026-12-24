//! Direct manipulation for 3D views: camera rays, object picking, and handles
//! that move, rotate and scale. Nothing here draws or reads input. A view
//! passes in the cursor and draws the returned lines with its own renderer,
//! so every studio behaves the same.

mod gizmo;
mod view;

pub use gizmo::{Axis, Change, Drag, Gizmo, Handle, Mode, Shape, Snap, Space};
pub use view::{Lens, View, pick};
