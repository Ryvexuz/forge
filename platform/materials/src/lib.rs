//! Materials that are made of connected nodes, without writing a shader.
//!
//! A [`MaterialDef`] has the nodes, their wires and the parameters that others may change, and is
//! saved as JSON; see `docs/MATERIALS.md`. [`KINDS`] says what nodes there are. [`compile`] turns
//! them into WGSL, of which only what an output needs is there. An [`InstanceDef`] is another
//! material that only has other values.
//!
//! Nothing here knows of a graphics card. What the text may use is in `scene/graphs.rs` of the
//! crate `gpu`, which puts it into the shaders of models.

mod average;
mod compile;
mod def;
mod edit;
mod file;
mod files;
mod kinds;
mod library;
mod ready;

pub use average::{Average, Places};
pub use compile::{
    Compiled, Fault, MAX_PICTURES, MAX_ROWS, PictureUse, Place, Slot, compile, gives, literal,
    widths,
};
pub use def::{
    As, Blend, InstanceDef, Laying, MaterialDef, MaterialFile, Node, Note, Parameter,
    ParameterKind, PictureOf, Sides, Touch, Value, Wire, Wrap,
};
pub use file::{MATERIAL_FORMAT, MATERIAL_VERSION, MAX_FILE_BYTES};
pub use files::FileUse;
pub use kinds::{
    Choice, GROUPS, Input, KINDS, Kind, OUTPUT, Opt, Port, Usual, Width, inputs_of, kind_of,
    outputs_of,
};
pub use library::walk;
pub use ready::{READY_MADE, ReadyMade};
