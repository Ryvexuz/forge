//! Cargo's JSON stream is a protocol, separate from the display log. Parse
//! every record, retaining one candidate, and check its paths after exit.
use foundation::path::Canonical as _;
use super::{DevWorkspaceState, JsonValue, err, parse_json};
use crate::dev_jobs;
use std::{
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy)]
pub(super) enum Target<'a> {
    Library {
        package: &'a str,
    },
    Named {
        name: &'a str,
        source: &'a Path,
        test: bool,
    },
}

impl Target<'_> {
    fn unexpected(self) -> &'static str {
        match self {
            Self::Library { .. } => "Unexpected Cargo test executable",
            Self::Named { .. } => "Unexpected Cargo executable",
        }
    }

    fn candidate(self, record: &JsonValue) -> Result<bool, String> {
        let profile = record
            .get("profile")
            .and_then(|p| p.get("test"))
            .and_then(JsonValue::as_bool);
        if matches!(self, Self::Library { .. }) && profile != Some(true) {
            return Ok(false);
        }
        if record
            .get("executable")
            .and_then(JsonValue::as_str)
            .is_none()
        {
            return Ok(false);
        }
        let target = record.get("target").ok_or("Missing target")?;
        Ok(match self {
            Self::Library { .. } => true,
            Self::Named { name, test, .. } => {
                target.get("name").and_then(JsonValue::as_str) == Some(name)
                    && profile == Some(test)
            }
        })
    }

    fn executable(
        self,
        record: JsonValue,
        manifest: &Path,
        build: &Path,
    ) -> Result<PathBuf, String> {
        let path = |v: &JsonValue, key: &str| {
            Path::new(
                v.get(key)
                    .and_then(JsonValue::as_str)
                    .ok_or("Missing artifact path")?,
            )
            .canonical()
            .map_err(err)
        };
        let manifest = manifest.canonical().map_err(err)?;
        let build = build.canonical().map_err(err)?;
        let target = record.get("target").ok_or("Missing target")?;
        let exe = record
            .get("executable")
            .and_then(JsonValue::as_str)
            .ok_or(self.unexpected())?;
        let exe_path = Path::new(exe).canonical().map_err(err)?;
        let stem = exe_path.file_stem().and_then(|s| s.to_str());
        let valid_target = match self {
            Self::Library { package } => {
                let target_name = package.replace('-', "_");
                path(target, "src_path")? == manifest.with_file_name("src").join("lib.rs")
                    && target.get("name").and_then(JsonValue::as_str) == Some(&target_name)
                    && stem.is_some_and(|s| s.starts_with(&format!("{target_name}-")))
                    && record
                        .get("filenames")
                        .and_then(JsonValue::as_array)
                        .is_some_and(|names| names.iter().any(|n| n.as_str() == Some(exe)))
            }
            Self::Named { source, name, .. } => {
                path(target, "src_path")? == source.canonical().map_err(err)?
                    && stem.is_some_and(|s| {
                        s == name || s.starts_with(&format!("{}-", name.replace('-', "_")))
                    })
            }
        };
        if !valid_target
            || path(&record, "manifest_path")? != manifest
            || !exe_path.starts_with(build)
            || !exe_path.is_file()
        {
            return Err(self.unexpected().into());
        }
        Ok(exe_path)
    }
}

struct Messages<'a> {
    target: Target<'a>,
    limit: usize,
    record: Vec<u8>,
    error: Option<String>,
    selected: Option<JsonValue>,
    done: bool,
}

impl<'a> Messages<'a> {
    fn new(target: Target<'a>) -> Self {
        Self {
            target,
            limit: code_editor::EditorConfig::default().message_bytes,
            record: Vec::new(),
            error: None,
            selected: None,
            done: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        // Keep draining to retain the actual exit status and error log even
        // if the stdout protocol cannot supply a debug image.
        if self.error.is_none() {
            self.error = self.read(bytes).err();
        }
    }

    fn read(&mut self, bytes: &[u8]) -> Result<(), String> {
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let line = part.strip_suffix(b"\n");
            let chunk = line.unwrap_or(part);
            if chunk.len() > self.limit + 1 - self.record.len() {
                return Err("Cargo JSON record exceeds the editor message budget".into());
            }
            self.record.extend_from_slice(chunk);
            if line.is_some() {
                if self.record.last() == Some(&b'\r') {
                    self.record.pop();
                }
                self.consume()?;
            }
        }
        Ok(())
    }

    fn consume(&mut self) -> Result<(), String> {
        if self.done {
            return Err("Trailing Cargo output".into());
        }
        if self.record.len() > self.limit {
            return Err("Cargo JSON record exceeds the editor message budget".into());
        }
        let value = parse_json(std::str::from_utf8(&self.record).map_err(err)?).map_err(err)?;
        self.record.clear();
        match value.get("reason").and_then(JsonValue::as_str) {
            Some("build-finished") => {
                self.done = value.get("success").and_then(JsonValue::as_bool) == Some(true);
            }
            Some("compiler-artifact") if self.target.candidate(&value)? => {
                if self.selected.is_some() {
                    return Err(self.target.unexpected().into());
                }
                self.selected = Some(value);
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(mut self) -> Result<JsonValue, String> {
        if let Some(e) = self.error {
            return Err(e);
        }
        if !self.record.is_empty() {
            self.consume()?;
        }
        if !self.done {
            return Err("Cargo build incomplete".into());
        }
        self.selected.ok_or_else(|| match self.target {
            Target::Library { .. } => "No lib test executable".into(),
            Target::Named { name, .. } => format!("No executable for target {name}"),
        })
    }
}

pub(super) fn build(
    dev: &mut DevWorkspaceState,
    command: &mut Command,
    label: String,
    root: &Path,
    manifest: &Path,
    build: &Path,
    target: Target<'_>,
) -> Result<PathBuf, String> {
    let mut messages = Messages::new(target);
    let (status, mut log) = dev_jobs::foreground(command, |bytes| messages.push(bytes))?;
    // A build can outlive an external source edit even on this synchronous path.
    dev.saved_source(root)?;
    let result = if status.success() {
        messages
            .finish()
            .and_then(|record| target.executable(record, manifest, build))
    } else {
        dev.show_output = true;
        Err("Build failed. Inspect log or jump to error".into())
    };
    if let Ok(exe) = &result {
        log.append_diagnostic(&format!("Debug image {}", exe.display()));
    }
    dev_jobs::publish_log(dev, label, status.code(), log.finish())?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json_escape;

    const FINISHED: &str = r#"{"reason":"build-finished","success":true}"#;
    const LIB: &str = r#"{"reason":"compiler-artifact","profile":{"test":true},"target":{"name":"widget"},"executable":"widget-test"}"#;

    #[test]
    fn long_stream_preserves_a_split_candidate_and_validates_real_paths_after_exit() {
        let exe = std::env::current_exe().unwrap().canonical().unwrap();
        let name = exe.file_stem().unwrap().to_str().unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let manifest = root.join("Cargo.toml");
        let source = root.join("src/lib.rs");
        let target = Target::Named {
            name,
            source: &source,
            test: false,
        };
        let mut messages = Messages::new(target);
        let selected = format!(
            r#"{{"reason":"compiler-artifact","profile":{{"test":false}},"target":{{"name":{},"src_path":{}}},"executable":{},"manifest_path":{},"note":"é"}}"#,
            json_escape(name),
            json_escape(source.to_str().unwrap()),
            json_escape(exe.to_str().unwrap()),
            json_escape(manifest.to_str().unwrap()),
        );
        for byte in format!("{selected}\r\n").as_bytes().chunks(1) {
            messages.push(byte);
        }
        let unrelated = format!(
            "{{\"reason\":\"compiler-message\",\"note\":\"{}\"}}\n",
            "x".repeat(1024)
        );
        for _ in 0..=messages.limit / unrelated.len() {
            messages.push(unrelated.as_bytes());
        }
        messages.push(FINISHED.as_bytes());
        let record = messages.finish().unwrap();
        assert_eq!(
            target
                .executable(record, &manifest, exe.parent().unwrap())
                .unwrap(),
            exe
        );
    }

    #[test]
    fn duplicate_missing_final_and_trailing_messages_are_never_accepted() {
        for (text, problem) in [
            (
                format!("{LIB}\n{LIB}\n{FINISHED}"),
                "Unexpected Cargo test executable",
            ),
            (format!("{LIB}\n"), "Cargo build incomplete"),
            (format!("{LIB}\n{FINISHED}\n{{}}"), "Trailing Cargo output"),
            (FINISHED.to_owned(), "No lib test executable"),
        ] {
            let mut messages = Messages::new(Target::Library { package: "widget" });
            messages.push(text.as_bytes());
            assert_eq!(messages.finish().unwrap_err(), problem);
        }
    }

    #[test]
    fn oversized_record_cannot_be_hidden_by_a_valid_tail() {
        let mut messages = Messages::new(Target::Library { package: "widget" });
        for chunk in vec![b' '; messages.limit + 2].chunks(8192) {
            messages.push(chunk);
        }
        messages.push(format!("\n{LIB}\n{FINISHED}").as_bytes());
        assert!(messages.finish().unwrap_err().contains("message budget"));
    }
}
