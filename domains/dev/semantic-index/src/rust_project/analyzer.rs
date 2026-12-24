use super::*;
use crate::analyzer_session::{Analyzer, object, string, uri};
use code_editor::{
    JsonValue as J, LspRange, PositionEncoding, buffer_pos_to_lsp, decode_file_uri,
    lsp_pos_to_buffer,
};

type Changes = BTreeMap<String, Vec<EditOp>>;
struct SourceMap<'a> {
    stage: &'a Stage,
    files: &'a RustDocuments,
}
impl SourceMap<'_> {
    fn name(&self, value: &J) -> Result<String> {
        let path = decode_file_uri(value.as_str().ok_or("missing location URI")?)
            .map_err(|e| e.to_string())?;
        for name in self.files.keys() {
            let expected =
                decode_file_uri(&uri(&self.stage.dir.join(name))?).map_err(|e| e.to_string())?;
            if path == expected || (cfg!(windows) && path.eq_ignore_ascii_case(&expected)) {
                return Ok(name.clone());
            }
        }
        Err("analyzer URI outside supplied sources".into())
    }

    fn location(&self, location: &J) -> Result<RustSite> {
        let file = self.name(location.get("uri").ok_or("missing URI")?)?;
        self.site(
            &file,
            location.get("range").ok_or("missing location range")?,
        )
    }

    fn site(&self, file: &str, range: &J) -> Result<RustSite> {
        let buf = self.files.get(file).ok_or("unknown source")?.buffer();
        let r = LspRange::from_json(range).map_err(|e| e.to_string())?;
        let convert =
            |pos| lsp_pos_to_buffer(buf, pos, PositionEncoding::Utf16).map_err(|e| e.to_string());
        let (start, end) = (convert(r.start)?, convert(r.end)?);
        if start >= end {
            return Err("empty or reversed analyzer range".into());
        }
        Ok(RustSite {
            file: file.to_owned(),
            start,
            end,
        })
    }

    fn edits(&self, workspace: &J, symbol: &RustSymbol, new_name: &str) -> Result<Changes> {
        let mut changes = Changes::new();
        let mut seen = BTreeSet::new();
        let mut parse = |file: String, edits: &J| -> Result<()> {
            if changes.contains_key(&file) {
                return Err("repeated file in rename".into());
            }
            let mut ops = Vec::new();
            for e in edits.as_array().ok_or("missing text edits")? {
                let site = self.site(&file, e.get("range").ok_or("missing edit range")?)?;
                if e.get("newText").and_then(J::as_str) != Some(new_name)
                    || !symbol.sites.contains(&site)
                    || !seen.insert(site.clone())
                {
                    return Err("rename edit inconsistent with references".into());
                }
                ops.push(EditOp::new(site.start..site.end, new_name));
            }
            if ops.is_empty() {
                return Err("empty file edit".into());
            }
            changes.insert(file, ops);
            Ok(())
        };
        match (workspace.get("changes"), workspace.get("documentChanges")) {
            (Some(J::Object(map)), None) => {
                for (path, edits) in map {
                    parse(self.name(&string(path))?, edits)?;
                }
            }
            (None, Some(J::Array(items))) => {
                for item in items {
                    if item.get("kind").is_some() {
                        return Err("resource operations unsupported".into());
                    }
                    let doc = item.get("textDocument").ok_or("missing edit document")?;
                    if !matches!(doc.get("version"), Some(J::Integer(1) | J::Null)) {
                        return Err("stale edit version".into());
                    }
                    parse(
                        self.name(doc.get("uri").ok_or("missing edit URI")?)?,
                        item.get("edits").ok_or("missing edits")?,
                    )?;
                }
            }
            _ => return Err("missing or ambiguous workspace edits".into()),
        }
        if seen != symbol.sites {
            return Err("incomplete project rename".into());
        }
        Ok(changes)
    }
}

pub(super) fn query(
    stage: &Stage,
    files: &RustDocuments,
    index: &SemanticIndex,
    file: &str,
    offset: usize,
    new_name: Option<&str>,
) -> Result<(RustSymbol, Changes)> {
    let doc = files.get(file).ok_or("unknown selected source")?;
    let position = buffer_pos_to_lsp(doc.buffer(), offset, PositionEncoding::Utf16)
        .map_err(|e| e.to_string())?
        .to_json();
    let mut client = Analyzer::start(stage.command("rust-analyzer"), &stage.dir, false, &|| false)?;
    for (name, doc) in files {
        client.open(&stage.dir.join(name), &doc.buffer().to_text())?;
    }
    let sources = SourceMap { stage, files };
    let text_doc = object([("uri", string(&uri(&stage.dir.join(file))?))]);
    let definition = loop {
        let answer = client.request(
            "textDocument/definition",
            object([
                ("textDocument", text_doc.clone()),
                ("position", position.clone()),
            ]),
        )?;
        match &answer {
            J::Null => {}
            J::Array(items) if items.is_empty() => {}
            J::Array(items) if items.len() == 1 => break sources.location(&items[0])?,
            J::Object(_) => break sources.location(&answer)?,
            _ => return Err("expected one definition".into()),
        }
        client.remaining("definition unavailable")?;
        std::thread::sleep(Duration::from_millis(100));
    };
    let declaration = index
        .definitions
        .iter()
        .find(|d| {
            d.file == definition.file
                && d.span == (definition.start, definition.end)
                && d.kind == SymbolKind::Function
        })
        .ok_or("definition is not an indexed function")?;
    let answer = client.request(
        "textDocument/references",
        object([
            ("textDocument", text_doc.clone()),
            ("position", position.clone()),
            ("context", object([("includeDeclaration", J::Bool(true))])),
        ]),
    )?;
    let mut sites = BTreeSet::new();
    for item in answer.as_array().ok_or("no reference response")? {
        let site = sources.location(item)?;
        let old = files[&site.file]
            .buffer()
            .slice_bytes(site.start..site.end)
            .map_err(|e| e.to_string())?;
        if old != declaration.name || !sites.insert(site) {
            return Err("aliased or duplicate reference".into());
        }
    }
    if !sites.contains(&definition)
        || !sites
            .iter()
            .any(|s| s.file == file && (s.start..s.end).contains(&offset))
    {
        return Err("missing selected symbol or declaration".into());
    }
    let symbol = RustSymbol {
        name: declaration.name.clone(),
        definition,
        sites,
    };
    let changes = if let Some(new_name) = new_name {
        let edit = client.request(
            "textDocument/rename",
            object([
                ("textDocument", text_doc),
                ("position", position),
                ("newName", string(new_name)),
            ]),
        )?;
        sources.edits(&edit, &symbol, new_name)?
    } else {
        Changes::new()
    };
    client.shutdown()?;
    Ok((symbol, changes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use code_editor::EditorConfig;

    #[test]
    fn workspace_edit_is_exact_and_confined() {
        let stage = Stage {
            dir: std::env::current_dir().unwrap().join("unit test"),
            toolchain: "stable".into(),
        };
        let name = "src/lib.rs";
        let file = stage.dir.join(name);
        let doc =
            Document::from_str_with_config("/*🌱*/ fn sum() {}\r\n", &EditorConfig::default());
        let files = RustDocuments::from([(name.into(), doc)]);
        let sources = SourceMap {
            stage: &stage,
            files: &files,
        };
        let symbol = RustSymbol {
            name: "sum".into(),
            definition: RustSite {
                file: name.into(),
                start: 12,
                end: 15,
            },
            sites: BTreeSet::from([RustSite {
                file: name.into(),
                start: 12,
                end: 15,
            }]),
        };
        let range = |start| {
            object([
                (
                    "start",
                    object([("line", J::Integer(0)), ("character", J::Integer(start))]),
                ),
                (
                    "end",
                    object([("line", J::Integer(0)), ("character", J::Integer(13))]),
                ),
            ])
        };
        let edit = |start| object([("range", range(start)), ("newText", string("total"))]);
        let package = |path: &Path, version, edits| {
            object([(
                "documentChanges",
                J::Array(vec![object([
                    (
                        "textDocument",
                        object([
                            ("uri", string(&uri(path).unwrap())),
                            ("version", J::Integer(version)),
                        ]),
                    ),
                    ("edits", J::Array(edits)),
                ])]),
            )])
        };
        let ops = sources
            .edits(&package(&file, 1, vec![edit(10)]), &symbol, "total")
            .unwrap();
        let next = apply_changes(&files, &ops).unwrap();
        assert_eq!(next[name].buffer().to_text(), "/*🌱*/ fn total() {}\r\n");
        for bad in [
            package(&file, 2, vec![edit(10)]),
            package(&file, 1, vec![edit(10), edit(10)]),
            package(&file, 1, vec![edit(9), edit(10)]),
            package(&file, 1, vec![edit(3)]),
            package(&file, 1, vec![]),
            package(&stage.dir.join("src/../src/lib.rs"), 1, vec![edit(10)]),
            package(&stage.dir.join("src/other.rs"), 1, vec![edit(10)]),
            object([(
                "documentChanges",
                J::Array(vec![object([("kind", string("delete"))])]),
            )]),
        ] {
            assert!(sources.edits(&bad, &symbol, "total").is_err(), "{bad:?}");
        }
        assert_eq!(files[name].buffer().to_text(), "/*🌱*/ fn sum() {}\r\n");
    }
}
