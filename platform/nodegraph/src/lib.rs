//! Node graphs, execution and persistence. Start with [`document::GraphDocument`]
//! to keep a loaded graph, its named assets and evaluation state together.

// This boundary is reserved for the future C interface.
pub mod capi;

pub mod autolayout;
#[forbid(unsafe_code)]
pub mod document;
#[forbid(unsafe_code)]
pub mod editor;
#[forbid(unsafe_code)]
pub mod eval;
#[forbid(unsafe_code)]
pub mod format;
#[forbid(unsafe_code)]
pub mod graph;
#[forbid(unsafe_code)]
pub mod history;
#[forbid(unsafe_code)]
pub mod kind;
#[forbid(unsafe_code)]
pub mod kinds;
#[forbid(unsafe_code)]
pub mod linked;
#[forbid(unsafe_code)]
pub mod subgraph;
#[forbid(unsafe_code)]
pub mod value;
#[forbid(unsafe_code)]
pub mod view;
#[forbid(unsafe_code)]
pub mod wasm_sandbox;
