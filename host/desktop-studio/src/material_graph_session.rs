//! Helpers for serializing, validating, and restoring unassigned material-graph
//! drafts inside the existing `BSSESSION 5\ndraft=` envelope (optionally wrapped
//! by the `BSSESSION 6` studio-documents outer envelope).
//!
//! Explicit saves (`save_session`, `project_save`, `project_save_as`) keep an
//! open unassigned draft through [`capture_with_draft`]; reopening restores it.

use std::path::Path;

use crate::{
    DesktopStudioApp, ProceduralTextureGraph, StudioSessionData, material_graph::MATH_GRAPH_DOC,
};
use asset_db::sha256_hex;
use nodegraph::document::GraphDocument;

/// Exact envelope markers shared with `session.rs`.
pub const DRAFT_HEADER: &str = "BSSESSION 5\ndraft=";
pub const DOCS_HEADER: &str = "BSSESSION 6\n";
pub const DOCS_END: &str = "docs_end\n";
pub const CHECKSUM_KEY: &str = "session_sha256=";

pub const MAX_DRAFT_BYTES: usize = 16 * 1024;
const MAX_SESSION_BYTES: usize = 128 * 1024;
const MODEL_BYTES: usize = 1 << 20;
const MAX_SAVED_BYTES: usize = MODEL_BYTES + MAX_SESSION_BYTES + 128;
const MAX_PROJECT_BYTES: usize = MAX_SAVED_BYTES + MAX_DRAFT_BYTES + 128;
const MAX_DOCS: usize = 64;
const MAX_DOCS_BYTES: usize = 8 << 20;
const MAX_FILE_BYTES: usize = MAX_PROJECT_BYTES + MAX_DOCS_BYTES + MAX_DOCS * 96 + 256;

impl DesktopStudioApp {
    /// A Math graph is staged only by math_graph_save. Comparing canonical text
    /// also makes editing a value back to its staged value clean again.
    pub(crate) fn has_pending_math_graph(&self) -> bool {
        self.math_graph.as_ref().is_some_and(|graph| {
            graph.node_count() != 0
                && !graph
                    .to_text()
                    .is_ok_and(|text| self.project_doc(MATH_GRAPH_DOC).as_ref() == Some(&text))
        })
    }

    pub(crate) fn check_math_replacement(&self) -> Result<(), String> {
        if self.has_pending_math_graph() {
            return Err(
                "Unsaved Math graph. Use math_graph_save or graph_abort kind=math first.".into(),
            );
        }
        Ok(())
    }

    /// Preserve a valid unstaged Math graph in a recovery copy without changing
    /// the project document or marking the working graph as saved.
    pub(crate) fn capture_graph_recovery(
        &self,
        data: &mut StudioSessionData,
        project: &Path,
    ) -> Result<(), String> {
        if self.needs_material_library() {
            self.check_material_library_at(project.parent().ok_or("Missing recovery folder")?)?;
        }
        if let Some(graph) = &self.math_graph
            && self.has_pending_math_graph()
        {
            graph
                .validate()
                .map_err(|e| format!("Cannot recover incomplete Math graph: {e}"))?;
            let text = graph.to_text().map_err(|e| e.to_string())?;
            data.set_studio_doc(MATH_GRAPH_DOC, text)?;
        }
        Ok(())
    }

    pub(crate) fn check_graph_replacement(&self) -> Result<(), String> {
        if self.graph_draft.is_some() {
            return Err("assign or abort the graph draft before loading".into());
        }
        self.check_math_replacement()
    }
}

/// Validates a serialized material-graph draft against the host bounds and
/// linked `.bsg` library rules in `library_dir`. Fails closed on any error.
pub fn validate_draft_text(draft_text: &str, library_dir: &Path) -> Result<GraphDocument, String> {
    if draft_text.is_empty() || draft_text.len() > MAX_DRAFT_BYTES {
        return Err("invalid draft length".into());
    }
    if draft_text.contains('\r') || !draft_text.ends_with('\n') {
        return Err("noncanonical draft line endings".into());
    }
    if !draft_text.starts_with("schema=1\nkind=graph\nnodes\n") {
        return Err("expected a bounded image graph draft".into());
    }
    let doc = ProceduralTextureGraph::open_graph_in_dir(draft_text, library_dir)?;
    let canonical = doc
        .write()
        .map_err(|e| format!("cannot canonicalize material graph draft: {e}"))?;
    if canonical != draft_text {
        return Err("noncanonical material graph draft".into());
    }
    Ok(doc)
}

/// Splits an optional outer `BSSESSION 6` studio-documents wrapper into
/// `(outer_docs_prefix, inner_core)` after verifying the outer checksum.
fn unwrap_docs_envelope(text: &str) -> Result<(Option<&str>, &str), String> {
    if !text.starts_with(DOCS_HEADER) {
        return Ok((None, text));
    }
    if text.len() > MAX_FILE_BYTES {
        return Err("project exceeds size limit".into());
    }
    let (body, checksum) = text
        .rsplit_once(CHECKSUM_KEY)
        .ok_or("missing project checksum")?;
    if checksum.strip_suffix('\n') != Some(sha256_hex(body.as_bytes()).as_str()) {
        return Err("project checksum mismatch".into());
    }
    let mut rest = &body[DOCS_HEADER.len()..];
    while let Some(entry) = rest.strip_prefix("doc=") {
        let (fields, payload) = entry.split_once('\n').ok_or("truncated studio document")?;
        let (_name, size) = fields.split_once(' ').ok_or("missing document size")?;
        let size = size
            .parse::<usize>()
            .ok()
            .filter(|n| *n <= MAX_DOCS_BYTES)
            .ok_or("invalid studio document size")?;
        let (_doc, after) = payload
            .split_at_checked(size)
            .ok_or("truncated studio document")?;
        rest = after
            .strip_prefix('\n')
            .ok_or("unterminated studio document")?;
    }
    let core_offset = body.len() - rest.len();
    let core = rest
        .strip_prefix(DOCS_END)
        .ok_or("missing end of studio documents")?;
    if core.starts_with(DOCS_HEADER) {
        return Err("nested studio documents".into());
    }
    let prefix_end = core_offset + DOCS_END.len();
    Ok((Some(&body[..prefix_end]), core))
}

/// Parses and validates a `BSSESSION 5\ndraft=` core envelope, returning the
/// raw draft slice and the inner project slice. Fails closed on any mismatch.
fn split_draft_core(core: &str) -> Result<(&str, &str), String> {
    if core.len() > MAX_PROJECT_BYTES {
        return Err("session exceeds size limit".into());
    }
    let envelope = core
        .strip_prefix(DRAFT_HEADER)
        .ok_or("session does not contain a material graph draft")?;
    let (body, checksum) = core
        .rsplit_once(CHECKSUM_KEY)
        .ok_or("missing recovery checksum")?;
    if checksum.strip_suffix('\n') != Some(sha256_hex(body.as_bytes()).as_str()) {
        return Err("recovery checksum mismatch".into());
    }
    let (length, rest) = envelope.split_once('\n').ok_or("missing draft length")?;
    let n = length
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=MAX_DRAFT_BYTES).contains(n))
        .ok_or("invalid draft length")?;
    let (draft, after_draft) = rest.split_at_checked(n).ok_or("truncated draft")?;
    let (project, _) = after_draft
        .rsplit_once(CHECKSUM_KEY)
        .ok_or("missing recovery checksum")?;
    // Ensure there is no stray content between the draft body and the outer
    // checksum other than the project itself.
    let reconstructed = format!("{DRAFT_HEADER}{n}\n{draft}{project}");
    if reconstructed != body {
        return Err("noncanonical draft envelope".into());
    }
    Ok((draft, project))
}

/// Serializes `base` together with an unassigned material-graph `draft` into a
/// canonical `BSSESSION 5\ndraft=` envelope (preserving any `BSSESSION 6`
/// studio-documents wrapper on `base`).
///
/// Refuses to double-wrap a `base` that already carries a draft, and performs
/// a full `StudioSessionData::from_text_in` round-trip check before returning.
pub fn capture_with_draft(
    base: &StudioSessionData,
    draft: &GraphDocument,
    library_dir: &Path,
) -> Result<String, String> {
    let draft_text = draft
        .write()
        .map_err(|e| format!("cannot serialize material graph draft: {e}"))?;
    capture_with_draft_text(base, &draft_text, library_dir)
}

/// Variant of [`capture_with_draft`] taking serialized canonical draft text.
pub fn capture_with_draft_text(
    base: &StudioSessionData,
    draft_text: &str,
    library_dir: &Path,
) -> Result<String, String> {
    validate_draft_text(draft_text, library_dir)?;

    let base_text = base.to_text();
    let (docs_prefix, project_core) = unwrap_docs_envelope(&base_text)?;
    if project_core.starts_with(DRAFT_HEADER) {
        return Err("base session already contains a graph draft".into());
    }
    if project_core.len() > MAX_SAVED_BYTES {
        return Err("project exceeds size limit".into());
    }

    let draft_body = format!("{DRAFT_HEADER}{}\n{draft_text}{project_core}", draft_text.len());
    let draft_core = format!(
        "{draft_body}{CHECKSUM_KEY}{}\n",
        sha256_hex(draft_body.as_bytes())
    );
    if draft_core.len() > MAX_PROJECT_BYTES {
        return Err("session with draft exceeds size limit".into());
    }

    let envelope = match docs_prefix {
        Some(prefix) => {
            let outer_body = format!("{prefix}{draft_core}");
            let outer = format!(
                "{outer_body}{CHECKSUM_KEY}{}\n",
                sha256_hex(outer_body.as_bytes())
            );
            if outer.len() > MAX_FILE_BYTES {
                return Err("project exceeds size limit".into());
            }
            outer
        }
        None => draft_core,
    };

    // Fail closed if `session.rs` rejects any part of the generated envelope.
    let verified = StudioSessionData::from_text_in(&envelope, library_dir)?;
    if verified.to_text() != envelope {
        return Err("generated draft envelope failed canonical round-trip check".into());
    }
    Ok(envelope)
}

/// Extracts and validates an unassigned material-graph draft from a serialized
/// session envelope without requiring callers to know private `session.rs` fields.
/// Returns `Ok(None)` when the valid session has no draft envelope.
pub fn restore_optional_draft(
    envelope: &str,
    library_dir: &Path,
) -> Result<(StudioSessionData, Option<GraphDocument>), String> {
    let data = StudioSessionData::from_text_in(envelope, library_dir)?;
    if data.to_text() != envelope {
        return Err("recovery checksum mismatch or noncanonical project".into());
    }
    let (_, core) = unwrap_docs_envelope(envelope)?;
    if !core.starts_with(DRAFT_HEADER) {
        return Ok((data, None));
    }
    let (draft_text, _) = split_draft_core(core)?;
    let doc = validate_draft_text(draft_text, library_dir)?;
    Ok((data, Some(doc)))
}

/// Validates and restores a required unassigned material-graph draft from a
/// serialized `BSSESSION 5\ndraft=` envelope (with optional `BSSESSION 6`
/// outer studio-documents wrapper). Fails closed on corrupt, truncated,
/// oversized, noncanonical, or draft-less payloads.
pub fn restore_draft(
    envelope: &str,
    library_dir: &Path,
) -> Result<(StudioSessionData, GraphDocument), String> {
    let (data, draft) = restore_optional_draft(envelope, library_dir)?;
    let doc = draft.ok_or("session does not contain a material graph draft")?;
    Ok((data, doc))
}
