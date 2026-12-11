//! `code_intel.analyze` providers (`tree_sitter_cst`, `tree_sitter_index`).

use agent_api::{
    AgentError, CapabilityContract, CapabilityOutcome, CapabilityProvider, ContractParameter,
    OutputFieldSpec, OutputShapeSpec, ProviderRegistry, ValidatedParams,
};
use code_editor::{CstDocument, SyntaxLanguage, TextBuffer};
use semantic_index::{Lang, SemanticIndex};

use super::contract_from_registry;

const DEFAULT_CST_SRC: &str =
    "pub fn compute_sum(a: i32, b: i32) -> i32 {\n    let s = a + b;\n    s\n}\n";
const DEFAULT_INDEX_SRC: &str =
    "pub fn entry_point() -> i32 { helper_fn() }\nfn helper_fn() -> i32 { 42 }\nfn dead_fn() -> i32 { 0 }\n";

pub fn register(reg: &mut ProviderRegistry) {
    reg.register(Box::new(TreeSitterCstProvider::new()))
        .expect("register code_intel.analyze/tree_sitter_cst");
    reg.register(Box::new(TreeSitterIndexProvider::new()))
        .expect("register code_intel.analyze/tree_sitter_index");
}

pub struct TreeSitterCstProvider {
    contract: CapabilityContract,
}

impl TreeSitterCstProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "code_intel.analyze",
            "tree_sitter_cst",
            &["parse_cst"],
            vec![
                ContractParameter::string_enum(
                    "language",
                    "Source language (rust|rs|python|py|json)",
                    "rust",
                    &["rust", "rs", "python", "py", "json"],
                ),
                ContractParameter::string_opt(
                    "source",
                    "Source code text to parse",
                    DEFAULT_CST_SRC,
                ),
                ContractParameter::bool_opt(
                    "apply_incremental_edit",
                    "Apply a trailing comment edit and incremental re-parse",
                    false,
                ),
            ],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("fold_count", "f64", "Extracted structural fold count"),
                    OutputFieldSpec::new("error_count", "f64", "Collected CST syntax error count"),
                    OutputFieldSpec::new("has_errors", "f64", "1.0 if CST contains syntax errors"),
                ],
                vec![
                    OutputFieldSpec::new("language", "string", "Resolved SyntaxLanguage"),
                    OutputFieldSpec::new("root_kind", "string", "Tree-sitter root node kind"),
                ],
                false,
            ),
            &["reject_unknown_keys", "reject_wrong_types", "read_only"],
        );
        Self { contract }
    }
}

impl Default for TreeSitterCstProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for TreeSitterCstProvider {
    fn capability_id(&self) -> &'static str {
        "code_intel.analyze"
    }

    fn backend_id(&self) -> &'static str {
        "tree_sitter_cst"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let lang_str = params.req_str("language")?;
        let lang = match lang_str.to_ascii_lowercase().as_str() {
            "rust" | "rs" => SyntaxLanguage::Rust,
            "python" | "py" => SyntaxLanguage::Python,
            "json" => SyntaxLanguage::Json,
            other => {
                return Err(AgentError::ValidationFailed(format!(
                    "parameter 'language' has unsupported value '{other}'"
                )));
            }
        };
        let src = params.req_str("source")?;
        let mut buf = TextBuffer::from_str(src);
        let mut cst =
            CstDocument::new(lang).map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        cst.parse_full(&buf)
            .map_err(|e| AgentError::ValidationFailed(e.to_string()))?;
        if params.req_bool("apply_incremental_edit")? && buf.len_bytes() >= 1 {
            let end = buf.len_bytes();
            let _ = cst.apply_edit_and_replace(&mut buf, end..end, "\n// edited\n");
        }
        let folds = cst.fold_ranges();
        let errors = cst.collect_errors(16);
        let root_kind = cst
            .tree()
            .map_or("none", |t| t.root_node().kind())
            .to_string();

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics.insert("fold_count".into(), folds.len() as f64);
        out.metrics.insert("error_count".into(), errors.len() as f64);
        out.metrics.insert(
            "has_errors".into(),
            if cst.has_errors() { 1.0 } else { 0.0 },
        );
        out.details
            .insert("language".into(), lang.as_str().to_string());
        out.details.insert("root_kind".into(), root_kind);
        Ok(out)
    }
}

pub struct TreeSitterIndexProvider {
    contract: CapabilityContract,
}

impl TreeSitterIndexProvider {
    pub fn new() -> Self {
        let contract = contract_from_registry(
            "code_intel.analyze",
            "tree_sitter_index",
            &["index_symbols"],
            vec![ContractParameter::string_opt(
                "source",
                "Rust source code text to index",
                DEFAULT_INDEX_SRC,
            )],
            OutputShapeSpec::backend_report(
                vec![
                    OutputFieldSpec::new("definition_count", "f64", "Indexed symbol definitions"),
                    OutputFieldSpec::new("reference_count", "f64", "Indexed symbol references"),
                    OutputFieldSpec::new("call_edge_sources", "f64", "Call-graph source count"),
                    OutputFieldSpec::new("dead_fn_count", "f64", "Unreachable function count"),
                ],
                vec![OutputFieldSpec::new(
                    "indexer",
                    "string",
                    "semantic_index::cst_index",
                )],
                false,
            ),
            &["reject_unknown_keys", "reject_wrong_types", "read_only"],
        );
        Self { contract }
    }
}

impl Default for TreeSitterIndexProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl CapabilityProvider for TreeSitterIndexProvider {
    fn capability_id(&self) -> &'static str {
        "code_intel.analyze"
    }

    fn backend_id(&self) -> &'static str {
        "tree_sitter_index"
    }

    fn contract(&self) -> &CapabilityContract {
        &self.contract
    }

    fn execute(&self, params: &ValidatedParams) -> Result<CapabilityOutcome, AgentError> {
        let src = params.req_str("source")?;
        let idx = SemanticIndex::build(&[("src/lib.rs", src, Lang::Rust)]);
        let dead = idx.dead_functions();

        let mut out = CapabilityOutcome::from_contract(&self.contract);
        out.metrics
            .insert("definition_count".into(), idx.definitions.len() as f64);
        out.metrics
            .insert("reference_count".into(), idx.references.len() as f64);
        out.metrics
            .insert("call_edge_sources".into(), idx.call_edges.len() as f64);
        out.metrics
            .insert("dead_fn_count".into(), dead.len() as f64);
        out.details
            .insert("indexer".into(), "semantic_index::cst_index".into());
        Ok(out)
    }
}
