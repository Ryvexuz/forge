//! Forge agent modeling surface (Layer 3 host crate).
//!
//! A compact declarative language (`.fmodel`), named parts on two kernels (`brep` default via
//! OCCT with a faceted pure-Rust fallback, `mesh` opt-in via `mesh_kernel`), transactional
//! evaluation with an invariant gate and strict rollback, compact spatial diffs, STEP/STL/3MF/OBJ/
//! USDA/USDZ export, a CPU 4-view PNG preview, DXF R12 blueprints, assembly contact classification,
//! 3D-printability checks, a deterministic LSCM UV unwrap and a four-tool MCP server (`eval`,
//! `inspect`, `tx`, `export`).
//!
//! ```no_run
//! use agent_model::{EvalOptions, ModelSession};
//! let mut s = ModelSession::default();
//! let diff = s.eval("plate = box(80, 50, 8) | holes(d=6.6, at=[(10,10), (70,40)])", &EvalOptions::default());
//! assert!(diff.is_ok());
//! ```

#![deny(unsafe_code)]

pub mod asset_gen_config_cli;
pub mod asset_gen_tools;
pub mod cli;
pub mod contacts;
pub mod diff;
pub mod drawing;
pub mod dsl;
pub mod error;
pub mod eval;
pub mod export;
pub mod features;
pub mod inspect;
pub mod kernel;
pub mod lint;
pub mod mcp;
pub mod ops;
pub mod preview;
pub mod print_check;
pub mod prov;
pub mod select;
pub mod session;
pub mod threemf;
pub mod tx;
pub mod usd;
pub mod uv;
pub mod workflow_catalog;
pub mod workflow_export;
pub mod workflow_mcp;

pub use contacts::{ContactKind, ContactOptions};
pub use error::{ErrorCode, ModelError, Pos};
pub use export::{ExportFormat, ExportOptions, ExportRecord};
pub use inspect::InspectRequest;
pub use kernel::{BrepBackend, KernelTag};
pub use mcp::{McpServer, ServerConfig, ToolError};
pub use preview::{PreviewOptions, View};
pub use print_check::PrintCheckOptions;
pub use session::{EvalOptions, ModelSession, SessionConfig};
pub use tx::TxOp;
pub use uv::{UvAtlas, UvOptions};
