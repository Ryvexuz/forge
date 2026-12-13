use super::*;
use code_editor::JsonValue as Json;
use std::{io::Read, process::Stdio};

pub(super) fn inspect(stage: &Stage, index: &SemanticIndex) -> Result<Vec<RustSite>> {
    let normal = check(stage, index, false)?;
    let tests = check(stage, index, true)?;
    Ok(normal.intersection(&tests).cloned().collect())
}

fn check(stage: &Stage, index: &SemanticIndex, test: bool) -> Result<BTreeSet<RustSite>> {
    let label = if test { "test" } else { "lib" };
    let path = stage.dir.join(format!("{label}.jsonl"));
    let log = fs::File::create_new(&path).map_err(|e| e.to_string())?;
    let mut command = stage.command("rustc");
    command.args([
        "--edition=2024",
        "--crate-name",
        "editor_analysis",
        "--error-format=json",
        "--emit=metadata",
        "--force-warn=dead_code",
        "src/lib.rs",
        "-o",
        &format!("{label}.rmeta"),
    ]);
    command.arg(if test { "--test" } else { "--crate-type=lib" });
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .map_err(|e| e.to_string())?;
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < Duration::from_secs(30) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("rustc {label} timed out or failed: {other:?}"));
            }
        }
    };
    if !status.success() {
        return Err(format!(
            "rustc {label} failed ({status}), see {}",
            path.display()
        ));
    }
    let mut log = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(4 * 1024 * 1024 + 1).read_to_string(&mut log))
        .map_err(|e| e.to_string())?;
    diagnostics(&log, index)
}

pub(super) fn diagnostics(log: &str, index: &SemanticIndex) -> Result<BTreeSet<RustSite>> {
    if log.len() > 4 * 1024 * 1024 || (!log.is_empty() && !log.ends_with('\n')) {
        return Err("truncated rustc diagnostics".into());
    }
    let mut dead = BTreeSet::new();
    for line in log.lines() {
        let item = Json::parse(line, 4 * 1024 * 1024, 64).map_err(|e| e.to_string())?;
        if item.get("$message_type").and_then(Json::as_str) != Some("diagnostic")
            || !matches!(
                item.get("level").and_then(Json::as_str),
                Some("warning" | "note" | "help")
            )
        {
            return Err("unexpected rustc diagnostic".into());
        }
        if item
            .get("code")
            .and_then(|code| code.get("code"))
            .and_then(Json::as_str)
            != Some("dead_code")
        {
            continue;
        }
        for span in item
            .get("spans")
            .and_then(Json::as_array)
            .ok_or("missing diagnostic spans")?
        {
            if !span
                .get("is_primary")
                .and_then(Json::as_bool)
                .ok_or("missing primary marker")?
            {
                continue;
            }
            let file = span
                .get("file_name")
                .and_then(Json::as_str)
                .ok_or("missing diagnostic file")?
                .replace('\\', "/");
            let start = span
                .get("byte_start")
                .and_then(Json::as_u64)
                .ok_or("missing diagnostic start")? as usize;
            let end = span
                .get("byte_end")
                .and_then(Json::as_u64)
                .ok_or("missing diagnostic end")? as usize;
            if index
                .definitions
                .iter()
                .any(|d| d.kind == SymbolKind::Function && d.file == file && d.span == (start, end))
            {
                dead.insert(RustSite { file, start, end });
            }
        }
    }
    Ok(dead)
}
