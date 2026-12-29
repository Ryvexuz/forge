//! Broadsword Semantic Code Index (`groups/dev/semantic-index`, Node 3.26).

mod analyzer_session;
pub mod bk_tree;
pub mod cst_index;
pub mod ident_words;
pub mod index;
pub mod lexer;
pub mod line_index;
pub mod myers_diff;
pub mod refactor;
pub mod rust_project;
pub mod rust_toolchain;
pub mod rust_workspace;
pub mod suffix_array;
pub mod syntax;
mod threads;

pub use cst_index::CstIndex;
pub use index::{RefSite, SemanticIndex, SymbolDef, SymbolKind};
pub use lexer::{Lang, TokKind, Token, tokenize};
pub use refactor::{RenameError, safe_rename};
pub use rust_project::{RustDocuments, RustLibrary, RustRename, RustSite, RustSymbol};
pub use rust_toolchain::{is_valid_toolchain_name, rust_tool_command};
pub use rust_workspace::{
    CrateGraph, ImplementationSite, PlanError, PlanObserver, ReferenceKind, RefreshStats,
    RenameVerification, RustWorkspaceIndex, WorkspaceCrate, WorkspaceDeadItem, WorkspaceItemKind,
    WorkspaceLocation, WorkspaceReference, WorkspaceRename, WorkspaceSymbol,
};
pub use syntax::{
    SyntaxBackend, SyntaxNode, SyntaxNodeSpec, SyntaxSpan, SyntaxTree, SyntaxTreeBuilder,
    TreeSitterBackend,
};
