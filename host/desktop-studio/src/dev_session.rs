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

impl DesktopStudioApp {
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
