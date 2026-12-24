//! Explicit local actions for a trusted Forge checkout. Reopening never builds or runs code.
use crate::{
    DesktopStudioApp, JsonValue, json_escape,
    modes_ui::{ModeUiAction, resolve_forge_and_repo_roots, resolve_scratch_file},
    parse_json,
    studio_shell::{
        DevWorkspaceState, StudioId,
        interactive::{read_cargo_package_name, replace_dev_file},
    },
    viewport::{StudioFramebuffer, VIEWPORT_RECT, rgb},
};
use asset_db::sha256_hex;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

const MAX_BOOKMARK: u64 = 16384;
fn workspace_key(root: &Path) -> Result<String, String> {
    let root = root.canonicalize().map_err(err)?;
    Ok(sha256_hex(
        root.to_str().ok_or("Non-UTF8 workspace")?.as_bytes(),
    ))
}
fn read_bookmark(path: &Path) -> Result<String, String> {
    if !fs::symlink_metadata(path).map_err(err)?.is_file() {
        return Err("Expected a bookmark file".into());
    }
    let mut s = String::new();
    fs::File::open(path)
        .map_err(err)?
        .take(MAX_BOOKMARK + 1)
        .read_to_string(&mut s)
        .map_err(err)?;
    if s.len() as u64 > MAX_BOOKMARK {
        return Err("Bookmark too large".into());
    }
    Ok(s)
}
fn bookmark(dev: &DevWorkspaceState, root: &Path) -> Result<String, String> {
    let (_, source) = dev.saved_source(root)?;
    if dev.show_output {
        return Err("Return to the source view to bookmark".into());
    }
    // Save a selection, never a copy of the working tree or the build log.
    let body = format!(
        "[{},{},{},{},{},{},{}]",
        json_escape(&dev.crates[dev.selected_crate_idx]),
        json_escape(&dev.files[dev.selected_file_idx]),
        dev.cursor_line,
        dev.cursor_col,
        json_escape(&dev.search_query),
        dev.editing,
        json_escape(&sha256_hex(source.as_bytes()))
    );
    let id = workspace_key(root)?;
    let text = format!("{}\n{body}", sha256_hex(format!("{id}\n{body}").as_bytes()));
    if text.len() as u64 > MAX_BOOKMARK {
        return Err("Bookmark too large".into());
    }
    let path = resolve_scratch_file(&format!("dev-{id}.bookmark"));
    fs::create_dir_all(path.parent().ok_or("No bookmark folder")?).map_err(err)?;
    match fs::File::create_new(&path) {
        Ok(mut f) => f
            .write_all(text.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(err)?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            replace_dev_file(&path, &read_bookmark(&path)?, &text)?
        }
        Err(e) => return Err(err(e)),
    }
    Ok("Bookmarked saved source in scratch".into())
}
fn reopen(root: &Path) -> Result<DevWorkspaceState, String> {
    let id = workspace_key(root)?;
    let text = read_bookmark(&resolve_scratch_file(&format!("dev-{id}.bookmark")))?;
    let (hash, body) = text.split_once('\n').ok_or("Bad bookmark")?;
    if hash != sha256_hex(format!("{id}\n{body}").as_bytes()) {
        return Err("Bookmark changed".into());
    }
    let data = parse_json(body).map_err(err)?;
    let Some([package, name, row, col, query, edit, digest]) = data.as_array() else {
        return Err("Bad bookmark".into());
    };
    let mut next = DevWorkspaceState::default();
    next.scan_workspace(root)?;
    let ci = next
        .crates
        .iter()
        .position(|s| Some(s.as_str()) == package.as_str())
        .ok_or("Bookmarked crate missing")?;
    next.select_crate(ci, root);
    let fi = next
        .files
        .iter()
        .position(|s| Some(s.as_str()) == name.as_str())
        .ok_or("Bookmarked source missing")?;
    next.select_file(fi, root);
    let (_, source) = next.saved_source(root)?;
    if digest.as_str() != Some(&sha256_hex(source.as_bytes())) {
        return Err("Bookmarked source changed".into());
    }
    let index = |v: &JsonValue| {
        v.as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("Bad cursor")
    };
    let (row, col) = (index(row)?, index(col)?);
    if !next
        .edit_lines
        .get(row)
        .is_some_and(|s| s.is_char_boundary(col))
    {
        return Err("Invalid source location".into());
    }
    next.move_cursor(row as isize);
    next.cursor_col = col;
    next.search_query = query.as_str().ok_or("Bad search")?.to_owned();
    next.editing = edit.as_bool().ok_or("Bad edit flag")?;
    Ok(next)
}

fn diff(dev: &mut DevWorkspaceState, root: &Path) -> Result<String, String> {
    let (path, _) = dev.saved_source(root)?;
    let file = path.strip_prefix(root).map_err(err)?;
    if !root.join(".git").exists() {
        return Err("No Git checkout at Forge root".into());
    }
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .args(["--no-pager", "--literal-pathspecs"])
            .args(args)
            .arg("--")
            .arg(file)
            .output()
            .map_err(err)?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned());
        }
        String::from_utf8(output.stdout).map_err(err)
    };
    git(&["ls-files", "--error-unmatch"])?;
    let patch = git(&["diff", "--no-color", "--no-ext-diff", "--no-textconv"])?;
    dev.last_command = format!("git diff -- {}", file.display());
    dev.last_output_lines = patch.lines().map(str::to_owned).collect();
    dev.show_output = true;
    dev.output_scroll = 0;
    dev.last_exit_code = Some(0);
    Ok(if patch.is_empty() {
        "No unstaged change"
    } else {
        "Saved file compared with Git index"
    }
    .into())
}

fn artifact(stdout: &str, manifest: &Path, package: &str, build: &Path) -> Result<PathBuf, String> {
    let mut found = None;
    let mut done = false;
    let manifest = manifest.canonicalize().map_err(err)?;
    let lib = manifest.with_file_name("src").join("lib.rs");
    let build = build.canonicalize().map_err(err)?;
    let target_name = package.replace('-', "_");
    for line in stdout.lines() {
        if done {
            return Err("Trailing Cargo output".into());
        }
        let j = parse_json(line).map_err(err)?;
        let reason = j.get("reason").and_then(JsonValue::as_str);
        if reason == Some("build-finished") {
            done = j.get("success").and_then(JsonValue::as_bool) == Some(true);
            continue;
        }
        if reason != Some("compiler-artifact")
            || j.get("profile")
                .and_then(|p| p.get("test"))
                .and_then(JsonValue::as_bool)
                != Some(true)
        {
            continue;
        }
        let Some(exe) = j.get("executable").and_then(JsonValue::as_str) else {
            continue;
        };
        let target = j.get("target").ok_or("Missing target")?;
        let path = |v: &JsonValue, key: &str| {
            Path::new(
                v.get(key)
                    .and_then(JsonValue::as_str)
                    .ok_or("Missing artifact path")?,
            )
            .canonicalize()
            .map_err(err)
        };
        let exe_path = Path::new(exe).canonicalize().map_err(err)?;
        if found.is_some()
            || path(&j, "manifest_path")? != manifest
            || path(target, "src_path")? != lib
            || target.get("name").and_then(JsonValue::as_str) != Some(&target_name)
            || !exe_path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with(&format!("{target_name}-")))
            || !j
                .get("filenames")
                .and_then(JsonValue::as_array)
                .is_some_and(|names| names.iter().any(|n| n.as_str() == Some(exe)))
            || !exe_path.starts_with(&build)
            || !exe_path.is_file()
        {
            return Err("Unexpected Cargo test executable".into());
        }
        found = Some(exe_path)
    }
    if !done {
        return Err("Cargo build incomplete".into());
    }
    found.ok_or_else(|| "No lib test executable".into())
}

/// A Cargo target the Dev workspace can build for debugging (GAP-11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevDebugTarget {
    /// `cargo test --lib --no-run` (the original path, kept unchanged).
    LibTest,
    /// `cargo build --bin <name>` for `src/main.rs` or `src/bin/<name>.rs`.
    Bin(String),
    /// `cargo test --test <name> --no-run` for `tests/<name>.rs`.
    IntegrationTest(String),
}

/// Maps a source path (relative to its crate) to the Cargo target owning it.
/// `src/main.rs` maps to the package-named binary, as Cargo does by default.
pub fn dev_debug_target(package: &str, file: &str) -> Result<DevDebugTarget, String> {
    let file = file.replace('\\', "/");
    let stem = |s: &str| s.strip_suffix(".rs").map(str::to_owned);
    let valid = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    };
    let target = if file == "src/main.rs" {
        DevDebugTarget::Bin(package.to_owned())
    } else if let Some(rest) = file.strip_prefix("src/bin/") {
        let name = match rest.split_once('/') {
            None => stem(rest),
            Some((dir, "main.rs")) => Some(dir.to_owned()),
            Some(_) => None,
        }
        .ok_or("Select a binary root under src/bin")?;
        DevDebugTarget::Bin(name)
    } else if let Some(rest) = file.strip_prefix("tests/") {
        let name = match rest.split_once('/') {
            None => stem(rest),
            Some((dir, "main.rs")) => Some(dir.to_owned()),
            Some(_) => None,
        }
        .ok_or("Select an integration test root under tests")?;
        DevDebugTarget::IntegrationTest(name)
    } else if file.starts_with("src/") && file.ends_with(".rs") {
        DevDebugTarget::LibTest
    } else {
        return Err("Select a Rust library source under src".into());
    };
    match &target {
        DevDebugTarget::Bin(n) | DevDebugTarget::IntegrationTest(n) if !valid(n) => {
            Err("Expected a conventional Cargo target name".into())
        }
        _ => Ok(target),
    }
}

fn target_artifact(
    stdout: &str,
    manifest: &Path,
    src: &Path,
    name: &str,
    test: bool,
    build: &Path,
) -> Result<PathBuf, String> {
    let manifest = manifest.canonicalize().map_err(err)?;
    let src = src.canonicalize().map_err(err)?;
    let build = build.canonicalize().map_err(err)?;
    let (mut found, mut done) = (None, false);
    for line in stdout.lines() {
        if done {
            return Err("Trailing Cargo output".into());
        }
        let j = parse_json(line).map_err(err)?;
        let reason = j.get("reason").and_then(JsonValue::as_str);
        if reason == Some("build-finished") {
            done = j.get("success").and_then(JsonValue::as_bool) == Some(true);
            continue;
        }
        if reason != Some("compiler-artifact") {
            continue;
        }
        let Some(exe) = j.get("executable").and_then(JsonValue::as_str) else {
            continue;
        };
        let target = j.get("target").ok_or("Missing target")?;
        if target.get("name").and_then(JsonValue::as_str) != Some(name)
            || j.get("profile")
                .and_then(|p| p.get("test"))
                .and_then(JsonValue::as_bool)
                != Some(test)
        {
            continue;
        }
        let path = |v: &JsonValue, key: &str| {
            Path::new(
                v.get(key)
                    .and_then(JsonValue::as_str)
                    .ok_or("Missing artifact path")?,
            )
            .canonicalize()
            .map_err(err)
        };
        let exe_path = Path::new(exe).canonicalize().map_err(err)?;
        let stem_ok = exe_path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s == name || s.starts_with(&format!("{}-", name.replace('-', "_"))));
        if found.is_some()
            || path(&j, "manifest_path")? != manifest
            || path(target, "src_path")? != src
            || !stem_ok
            || !exe_path.starts_with(&build)
            || !exe_path.is_file()
        {
            return Err("Unexpected Cargo executable".into());
        }
        found = Some(exe_path);
    }
    if !done {
        return Err("Cargo build incomplete".into());
    }
    found.ok_or_else(|| format!("No executable for target {name}"))
}

/// The selected source's bin or integration-test target. `None` keeps the
/// original library-test path (and its error messages) for everything else.
fn selected_debug_target(dev: &DevWorkspaceState, root: &Path) -> Option<DevDebugTarget> {
    let package = read_cargo_package_name(&root.join(dev.crates.get(dev.selected_crate_idx)?))?;
    match dev_debug_target(&package, dev.files.get(dev.selected_file_idx)?) {
        Ok(DevDebugTarget::LibTest) | Err(_) => None,
        Ok(target) => Some(target),
    }
}

impl DesktopStudioApp {
    /// Builds the selected `--bin` or `--test` target with full debug info and
    /// prepares the debug panel on the selected source.
    fn build_debug_target(&mut self, root: &Path, repo: &Path) -> Result<String, String> {
        let dev = &mut self.workspace.interactive.dev;
        let target = selected_debug_target(dev, root).ok_or("Select a bin or test target")?;
        let (source, _) = dev.saved_source(root)?;
        let source = source.to_owned();
        let directory = root.join(&dev.crates[dev.selected_crate_idx]);
        let package = read_cargo_package_name(&directory).ok_or("Missing package name")?;
        if !package
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        {
            return Err("Expected a conventional Cargo package name".into());
        }
        let manifest = directory.join("Cargo.toml");
        let build = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| repo.join("build"));
        if !build.is_absolute() || !build.is_dir() {
            return Err("Select an existing absolute shared Cargo target directory".into());
        }
        let mut command = Command::new("cargo");
        command.current_dir(root);
        let (name, test, label) = match &target {
            DevDebugTarget::Bin(name) => {
                command.args(["build", "--offline", "-j1", "--bin", name]);
                command
                    .arg("--config")
                    .arg(format!("profile.dev.package.{package}.debug=2"));
                (
                    name.clone(),
                    false,
                    format!("cargo build --offline --bin {name}"),
                )
            }
            DevDebugTarget::IntegrationTest(name) => {
                command.args(["test", "--offline", "-j1", "--no-run", "--test", name]);
                command
                    .arg("--config")
                    .arg(format!("profile.test.package.{package}.debug=2"));
                (
                    name.clone(),
                    true,
                    format!("cargo test --offline --no-run --test {name}"),
                )
            }
            DevDebugTarget::LibTest => unreachable!("library tests use the original path"),
        };
        let output = command
            .args([
                "--message-format=json-render-diagnostics",
                "--manifest-path",
            ])
            .arg(&manifest)
            .arg("--target-dir")
            .arg(&build)
            .output()
            .map_err(err)?;
        dev.last_command = format!("{label} ({package})");
        dev.last_exit_code = output.status.code();
        dev.last_output_lines = String::from_utf8_lossy(&output.stderr)
            .lines()
            .map(str::to_owned)
            .collect();
        dev.output_scroll = dev.last_output_lines.len().saturating_sub(8);
        if !output.status.success() {
            dev.show_output = true;
            return Err("Build failed. Inspect log or jump to error".into());
        }
        let exe = target_artifact(
            std::str::from_utf8(&output.stdout).map_err(err)?,
            &manifest,
            &source,
            &name,
            test,
            &build,
        )?;
        let row = dev.cursor_line;
        dev.last_output_lines
            .push(format!("Debug image {}", exe.display()));
        self.prepare_rust_debug(&exe, &source)?;
        self.workspace.interactive.dev.move_cursor(row as isize);
        Ok(match target {
            DevDebugTarget::Bin(n) => format!("Built {package} bin {n}"),
            _ => format!("Built {package} test {name}"),
        })
    }

    /// Starts `cargo check|test|clippy` for the selected crate on the background pool.
    pub(crate) fn start_dev_cargo(
        &mut self,
        repo_root: PathBuf,
        kind: crate::dev_jobs::DevCargoKind,
    ) -> Result<(), String> {
        if self.dev_cargo.is_some() {
            return Err("A Dev Cargo job is already running".into());
        }
        let job = crate::dev_jobs::DevCargoJob::start(
            &mut self.bg_pool,
            &self.workspace.interactive.dev,
            repo_root,
            kind,
            Some(self.session_identity.clone()),
        )?;
        self.mode_status = format!("{} running in background", kind.label());
        self.dev_cargo = Some(job);
        Ok(())
    }

    /// True while a Dev Cargo job is pending.
    #[must_use]
    pub fn dev_cargo_running(&self) -> bool {
        self.dev_cargo.is_some()
    }

    pub(crate) fn retire_dev_cargo(&mut self) {
        if let Some(job) = self.dev_cargo.take() {
            self.bg_pool.request_cancel(job.job_id);
            job.stop();
            // Stop owns the direct child. The worker may still be unwinding
            // its pipes, but can no longer publish into any editor.
            let _ = self.bg_pool.take_job(job.job_id);
            if self.mode_status == format!("{} running in background", job.kind.label()) {
                self.mode_status.clear();
            }
        }
    }

    /// Applies a finished Dev Cargo job and keeps the code-editor mirror current.
    pub(crate) fn poll_dev_cargo(&mut self) {
        if self.active_studio == StudioId::DevSelfHost && self.debug.is_none() {
            let _ = self.workspace.interactive.dev.sync_code_buffer();
        }
        let Some(job) = self.dev_cargo.as_ref() else {
            return;
        };
        let (job_id, kind) = (job.job_id, job.kind);
        let dev = &self.workspace.interactive.dev;
        if self.debug.is_some() || !job.still_selected(dev, &self.session_identity) {
            self.retire_dev_cargo();
            return;
        }
        let result = match job.poll() {
            crate::dev_jobs::JobPoll::Pending => return,
            crate::dev_jobs::JobPoll::Ready(result) => result,
            crate::dev_jobs::JobPoll::TerminatedWithoutResult(reason) => {
                Err(format!("{} {reason}", kind.label()))
            }
        };
        if let Some(handle) = self.bg_pool.take_job(job_id) {
            handle.wait();
        }
        let result = if result.is_ok() && !job.current_content(dev) {
            Err(format!(
                "{} result discarded because its input changed",
                kind.label()
            ))
        } else {
            result
        };
        self.dev_cargo = None;
        let result = result.and_then(|outcome| {
            crate::dev_jobs::publish(&mut self.workspace.interactive.dev, outcome)
        });
        if self.active_studio == StudioId::DevSelfHost
            && self.mode_status == format!("{} running in background", kind.label())
        {
            self.mode_status = match result {
                Ok(code) => format!("{} exit {code}", kind.label()),
                Err(e) => e,
            };
        }
    }

    pub(crate) fn dev_rename_root(&self) -> Result<PathBuf, String> {
        if self.active_studio != StudioId::DevSelfHost || self.debug.is_some() {
            return Err("Open the Dev workspace first".into());
        }
        if self.dev_cargo.is_some() {
            return Err("Wait for the Dev Cargo job before renaming".into());
        }
        resolve_forge_and_repo_roots()
            .map(|(root, _)| root)
            .ok_or_else(|| "No Forge workspace".into())
    }

    pub(crate) fn begin_dev_rename(&mut self) -> Result<(), String> {
        let root = self.dev_rename_root()?;
        self.mode_status = self.workspace.interactive.dev.begin_rename(&root)?;
        Ok(())
    }

    /// Renames the symbol under the Dev cursor to `new_name` across the workspace.
    pub fn dev_safe_rename(&mut self, new_name: &str) -> Result<String, String> {
        let root = self.dev_rename_root()?;
        let status = self
            .workspace
            .interactive
            .dev
            .safe_rename(&root, new_name)?;
        self.mode_status = status.clone();
        Ok(status)
    }

    pub(super) fn dev_session_action(&mut self, action: ModeUiAction) -> Result<(), String> {
        if self.active_studio != StudioId::DevSelfHost || self.debug.is_some() {
            return Err("Open the Dev workspace first".into());
        }
        let (root, repo) = resolve_forge_and_repo_roots().ok_or("No Forge workspace")?;
        let dev = &mut self.workspace.interactive.dev;
        dev.require_clean_buffers()?;
        self.mode_status = match action {
            ModeUiAction::DevBookmark => bookmark(dev, &root)?,
            ModeUiAction::DevReopen => {
                *dev = reopen(&root)?;
                "Reopened saved source".into()
            }
            ModeUiAction::DevDiff => diff(dev, &root)?,
            ModeUiAction::DevGoToDefinition => dev.go_to_definition(&root)?,
            ModeUiAction::DevSafeRename => {
                // Explicit callers of execute_mode_ui_action supply the
                // destination. The interactive button never reads FIND.
                let name = dev.search_query.trim().to_owned();
                if name.is_empty() {
                    return Err("Type the new name in FIND, then RENAME".into());
                }
                return self.dev_safe_rename(&name).map(|_| ());
            }
            ModeUiAction::DevBuildDebug if selected_debug_target(dev, &root).is_some() => {
                self.build_debug_target(&root, &repo)?
            }
            ModeUiAction::DevBuildDebug => {
                let (source, _) = dev.saved_source(&root)?;
                let directory = root.join(&dev.crates[dev.selected_crate_idx]);
                if !source.starts_with(directory.join("src"))
                    || source.extension().is_none_or(|s| s != "rs")
                {
                    return Err("Select a Rust library source under src".into());
                }
                let package = read_cargo_package_name(&directory).ok_or("Missing package name")?;
                if !package
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                {
                    return Err("Expected a conventional Cargo package name".into());
                }
                let manifest = directory.join("Cargo.toml");
                let build = std::env::var_os("CARGO_TARGET_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| repo.join("build"));
                if !build.is_absolute() || !build.is_dir() {
                    return Err("Select an existing absolute shared Cargo target directory".into());
                }
                let output = Command::new("cargo")
                    .current_dir(&root)
                    .args([
                        "test",
                        "--offline",
                        "-j1",
                        "--lib",
                        "--no-run",
                        "--message-format=json-render-diagnostics",
                        "--manifest-path",
                    ])
                    .arg(&manifest)
                    .arg("--target-dir")
                    .arg(&build)
                    .arg("--config")
                    .arg(format!("profile.test.package.{package}.debug=2"))
                    .output()
                    .map_err(err)?;
                dev.last_command = format!("cargo test --offline --lib --no-run ({package})");
                dev.last_exit_code = output.status.code();
                dev.last_output_lines = String::from_utf8_lossy(&output.stderr)
                    .lines()
                    .map(str::to_owned)
                    .collect();
                dev.output_scroll = dev.last_output_lines.len().saturating_sub(8);
                if !output.status.success() {
                    dev.show_output = true;
                    return Err("Build failed. Inspect log or jump to error".into());
                }
                let exe = artifact(
                    std::str::from_utf8(&output.stdout).map_err(err)?,
                    &manifest,
                    &package,
                    &build,
                )?;
                let source = dev.saved_source(&root)?.0.to_owned();
                let row = dev.cursor_line;
                dev.last_output_lines
                    .push(format!("Debug image {}", exe.display()));
                self.prepare_rust_debug(&exe, &source)?;
                self.workspace.interactive.dev.move_cursor(row as isize);
                format!("Built {package} lib test")
            }
            _ => return Err("Unknown Dev command".into()),
        };
        Ok(())
    }
}

pub(super) fn present(fb: &mut StudioFramebuffer, dev: &DevWorkspaceState, status: &str) {
    if let Some(review) = &dev.code.rename {
        return crate::modes_ui::render_rename(fb, review, status);
    }
    let (left, top, w, h) = VIEWPORT_RECT;
    let bg = rgb(18, 23, 33);
    let text = rgb(211, 223, 238);
    let accent = rgb(129, 218, 186);
    fb.fill_rect(left, top, w, h, bg);
    let title = if dev.show_output {
        dev.last_command.clone()
    } else {
        format!(
            "{}/{}    {}:{}    {}",
            dev.crates
                .get(dev.selected_crate_idx)
                .map_or("Forge", String::as_str),
            dev.files
                .get(dev.selected_file_idx)
                .map_or("Select Scan", String::as_str),
            dev.cursor_line + 1,
            dev.cursor_col + 1,
            if dev.dirty {
                "UNSAVED"
            } else if dev.editing {
                "EDITING"
            } else {
                "SOURCE"
            }
        )
    };
    let clip = |s: &str| s.chars().take(134).collect::<String>();
    fb.draw_text(left + 16, top + 16, 1, &clip(&title), accent);
    let (lines, start) = if dev.show_output {
        (&dev.last_output_lines, dev.output_scroll)
    } else {
        (&dev.edit_lines, dev.cursor_line.saturating_sub(14))
    };
    let synced = !dev.show_output && dev.edit_text().is_some_and(|t| t == dev.code.text());
    for (i, s) in lines.iter().enumerate().skip(start).take(31) {
        let y = top + 46 + ((i - start) * 16) as i32;
        let mut value = s.clone();
        let color = if dev.show_output {
            if s.starts_with('+') {
                accent
            } else if s.starts_with('-') {
                rgb(246, 137, 114)
            } else {
                text
            }
        } else if i == dev.cursor_line {
            fb.fill_rect(left + 8, y - 4, w - 16, 15, rgb(43, 59, 75));
            if dev.editing && s.is_char_boundary(dev.cursor_col) {
                value.insert(dev.cursor_col, '|')
            }
            rgb(253, 214, 125)
        } else {
            // Colour tokens from the code-editor Highlighter mirror when it matches.
            let spans = dev.code.line_spans(i);
            if synced && !spans.is_empty() {
                let gutter = format!("{:>5}   ", i + 1);
                fb.draw_text(left + 16, y, 1, &gutter, text);
                let shown = clip(&value);
                let mut x = left + 16 + fb.measure_text_w(&gutter, 1);
                let mut at = 0;
                for (start, end, kind) in spans {
                    let (start, end) = (start.min(shown.len()), end.min(shown.len()));
                    if start > at && shown.is_char_boundary(start) {
                        fb.draw_text(x, y, 1, &shown[at..start], text);
                        x += fb.measure_text_w(&shown[at..start], 1);
                        at = start;
                    }
                    if end > at && shown.is_char_boundary(end) && shown.is_char_boundary(at) {
                        let piece = &shown[at..end];
                        fb.draw_text(x, y, 1, piece, crate::dev_editor::capture_color(kind));
                        x += fb.measure_text_w(piece, 1);
                        at = end;
                    }
                }
                if at < shown.len() && shown.is_char_boundary(at) {
                    fb.draw_text(x, y, 1, &shown[at..], text);
                }
                continue;
            }
            text
        };
        fb.draw_text(
            left + 16,
            y,
            1,
            &format!("{:>5}   {}", i + 1, clip(&value)),
            color,
        );
    }
    fb.draw_text(left + 16, top + h - 20, 1, &clip(status), accent);
}
