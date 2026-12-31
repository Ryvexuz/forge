//! Navigation for computer-controlled characters.
//!
//! A [`NavMesh`] turns triangles into the surface one [`AgentShape`] can walk
//! on, in tiles that are built again only when what lies over them changes, and
//! answers questions about it: the closest walkable point, paths with area
//! costs and links, straight walks, random points. A [`Crowd`] leads many
//! agents over such surfaces and keeps them out of each other's way; it says
//! how fast each wants to go and leaves the moving to the game.
//!
//! Built tiles can be kept in a [`TileStore`], so that the next start has them at once.
//!
//! +Y is up and the units are metres and seconds. The same calls with the same
//! input give the same results on the same build, with any number of threads.
//!
//! A tile is cut into square columns, as [Recast](https://github.com/recastnavigation/recastnavigation)
//! does it, but heights and distances are measured to the triangles themselves.
//!
//! ```
//! use std::sync::Arc;
//! use foundation::vec::Vec3;
//! use navigation::{AgentShape, BuildSettings, Filter, Geometry, NavMesh};
//!
//! // A floor of 10 m by 10 m, counter-clockwise seen from above.
//! let floor = Geometry {
//!     vertices: vec![
//!         Vec3::new(0.0, 0.0, 0.0),
//!         Vec3::new(0.0, 0.0, 10.0),
//!         Vec3::new(10.0, 0.0, 10.0),
//!         Vec3::new(10.0, 0.0, 0.0),
//!     ],
//!     triangles: vec![[0, 1, 2], [0, 2, 3]],
//!     areas: Vec::new(),
//!     solid: false,
//!     bodies: Vec::new(),
//! };
//! let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
//! mesh.set_source(1, Arc::new(floor)).unwrap();
//! mesh.rebuild();
//! let path = mesh
//!     .find_path(Vec3::new(1.0, 0.0, 1.0), Vec3::new(9.0, 0.0, 9.0), &Filter::default())
//!     .unwrap();
//! assert!(path.complete);
//! assert!((path.length() - 11.31).abs() < 0.1);
//! ```

#![forbid(unsafe_code)]

mod again;
mod build;
mod changes;
mod crowd;
mod field;
mod geom;
mod kept;
mod mesh;
mod net;
mod orca;
mod outline;
mod path;
mod polygons;
mod query;
mod regions;
mod room;
mod save;
mod survey;
mod tile;
mod types;

pub use crowd::{AgentParams, AgentState, Crowd, CrowdSettings, Status};
pub use kept::TileStore;
pub use mesh::{BuildReport, BuiltTile, NavMesh, Sorted, Sorter, TileJob};
pub use path::{Hop, NavPoint, Path, PathError, PathPoint, Step, Wall};
pub use query::PathQuery;
pub use survey::{Survey, Surveyor, Way};
pub use tile::PolyRef;
pub use types::*;
