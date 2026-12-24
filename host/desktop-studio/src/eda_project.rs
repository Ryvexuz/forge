//! Fixed-footprint two-net continuity coupon. A draft may have opens and
//! floating copper. Publication always rechecks the exact current geometry.
use crate::{
    DesktopStudioApp,
    capability_pipeline::providers::studio_workflows::{
        build_eda_pcb_board, execute_real_eda_board_fab_package, execute_real_eda_drc,
        execute_real_eda_gerber,
    },
    eda_board_doc::{
        EdaBoardDocument, FAB_BUNDLE_BOARD_FILE, FAB_BUNDLE_MANIFEST_FILE, verify_fab_bundle,
    },
    modes_ui::{ModeUiAction, resolve_scratch_file},
    path_requests::{target_exists, write_folder_staged},
    studio_shell::{EdaStudioState, StudioId, StudioMode},
    viewport::{StudioFramebuffer, VIEWPORT_RECT, rgb},
};
use asset_db::sha256_hex;
use eda_pcb::{Layer, export_fab_files, fab::export_outline, verify_fab_round_trip};
use live_link::LiveDocument;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

pub(crate) fn validate(eda: &EdaStudioState) -> Result<(), String> {
    if (eda.width, eda.height) != (16, 10)
        || eda.active_layer > 1
        || eda.top_copper.len() != 160
        || eda.bottom_copper.len() != 160
    {
        return Err("Expected a 16x10 board with two layers".into());
    }
    let template = EdaStudioState::default();
    if eda.pads.len() != template.pads.len()
        || eda.pads.iter().zip(&template.pads).any(|(p, q)| {
            (p.x, p.y, p.net, &p.label) != (q.x, q.y, q.net, &q.label)
                || eda.top_copper[q.y * 16 + q.x]
                || eda.bottom_copper[q.y * 16 + q.x]
        })
    {
        return Err("Unexpected header positions, ownership or copper on pad cells".into());
    }
    Ok(())
}

fn bits(grid: &[bool]) -> String {
    grid.iter().map(|&v| if v { '1' } else { '0' }).collect()
}
fn encode(eda: &EdaStudioState) -> Result<String, String> {
    validate(eda)?;
    let body = format!(
        "BSPCB1 HEADER2_MM\n{}\n{}\n{}\n",
        eda.active_layer,
        bits(&eda.top_copper),
        bits(&eda.bottom_copper)
    );
    Ok(format!("{body}{}\n", sha256_hex(body.as_bytes())))
}

fn decode(file: &Path) -> Result<EdaStudioState, String> {
    let mut bytes = String::new();
    fs::File::open(file)
        .map_err(error)?
        .take(512)
        .read_to_string(&mut bytes)
        .map_err(error)?;
    let lines: Vec<_> = bytes.lines().collect();
    let ["BSPCB1 HEADER2_MM", layer, top, bottom, _] = lines.as_slice() else {
        return Err("Unknown board format".into());
    };
    let grid = |s: &str| s.bytes().map(|c| c == b'1').collect();
    let mut eda = EdaStudioState {
        active_layer: layer.parse().map_err(error)?,
        top_copper: grid(top),
        bottom_copper: grid(bottom),
        ..EdaStudioState::default()
    };
    if encode(&eda)? != bytes {
        return Err("Board checksum or encoding mismatch".into());
    }
    execute_real_eda_drc(&mut eda)?;
    Ok(eda)
}

fn write_new(file: &Path, text: &str) -> Result<(), String> {
    let mut f = fs::File::create_new(file).map_err(|e| format!("Choose a new file: {e}"))?;
    f.write_all(text.as_bytes())
        .and_then(|_| f.sync_all())
        .map_err(error)
}
fn folder_or_file(arg: &str, command: &str) -> Result<PathBuf, String> {
    if !arg.is_empty() {
        return Ok(arg.into());
    }
    if command == "eda_verify" {
        return Err("Expected eda_verify DIR".into());
    }
    let root = resolve_scratch_file("");
    fs::create_dir_all(&root).map_err(error)?;
    if command == "eda_open" {
        let mut latest = None;
        for item in fs::read_dir(&root).map_err(error)? {
            let name = item.map_err(error)?.file_name();
            if let Some(id) = name
                .to_str()
                .and_then(|n| n.strip_prefix("eda-"))
                .and_then(|n| n.strip_suffix(".bspcb"))
                .and_then(|n| n.parse::<u128>().ok())
            {
                latest = latest.max(Some(id));
            }
        }
        return Ok(root.join(format!(
            "eda-{}.bspcb",
            latest.ok_or("No quick saved board")?
        )));
    }
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(error)?
        .as_nanos();
    Ok(root.join(if command == "eda_save" {
        format!("eda-{id}.bspcb")
    } else {
        format!("eda-review-{id}")
    }))
}

const ACCEPTANCE: &str = "Review only. External validation and fabrication pending (X05).
Two-layer passive continuity coupon. No components fitted.
Outline 39.10 x 23.86 mm at stroke center. All layers viewed from top.
The editor grid lists rows in increasing Y down the panel. File and preview Y point up.
Four plated 0.70 mm holes in 1.40 mm pads. Pitch between pins 12.70 mm.
VCC  U1.VCC (5.58,5.58)  J1.VCC (33.52,5.58)
GND  U1.GND (5.58,18.28) J1.GND (33.52,18.28)
Check both copper layers, outline and drill registration in an independent viewer.
No mask, silk, stack-up or tolerance specification. Obtain review before fabrication.
Physical acceptance pending authorization. Record the board revision, inspection
and unpowered measurements for each pair. Each named net must have continuity,
the two nets must be isolated and both faces of each plated hole connected.
Record any misplaced or missing holes, broken traces or bridges as failures.
";

fn bundle(eda: &mut EdaStudioState, dir: &Path, verify: bool) -> Result<(), String> {
    if execute_real_eda_drc(eda)? != 0 {
        return Err("DRC failed. Complete the two direct header lanes".into());
    }
    let board = build_eda_pcb_board(eda)?;
    let fab = export_fab_files(&board).map_err(error)?;
    verify_fab_round_trip(&board, &fab, 1e-6).map_err(error)?;
    let mut files = vec![
        ("board.bspcb", encode(eda)?),
        ("top.gbr", fab.top_copper_gbr),
        ("bottom.gbr", fab.bottom_copper_gbr),
        ("outline.gbr", export_outline(&board).map_err(error)?),
        ("holes.drl", fab.drill_excellon),
        ("acceptance.txt", ACCEPTANCE.to_owned()),
    ];
    let mut manifest = String::from("BSPCB-REVIEW-1 mm\n");
    for (name, text) in &files {
        manifest.push_str(&format!("{}  {name}\n", sha256_hex(text.as_bytes())))
    }
    files.push(("manifest.txt", manifest));
    if verify {
        for entry in fs::read_dir(dir).map_err(error)? {
            let name = entry.map_err(error)?.file_name();
            if !files.iter().any(|(n, _)| name == *n) {
                return Err(format!("Unexpected file: {}", name.to_string_lossy()));
            }
        }
        for (name, text) in files {
            check_board_file(dir, name, text.as_bytes())?;
        }
    } else {
        fs::create_dir(dir).map_err(|e| format!("Choose a new bundle directory: {e}"))?;
        for (name, text) in files {
            write_new(&dir.join(name), &text)?;
        }
    }
    Ok(())
}

fn check_board_file(dir: &Path, name: &str, expected: &[u8]) -> Result<(), String> {
    let path = dir.join(name);
    let meta = fs::symlink_metadata(&path).map_err(|e| format!("{name}: {e}"))?;
    let mismatch = || format!("Stale or different board file: {name}");
    if !meta.is_file() || meta.len() != expected.len() as u64 {
        return Err(mismatch());
    }
    let mut actual = Vec::new();
    fs::File::open(path)
        .map_err(error)?
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut actual)
        .map_err(error)?;
    if actual != expected {
        return Err(mismatch());
    }
    Ok(())
}

/// Direct commands always request a new directory. The folder chooser can
/// also publish into an existing empty folder and explicitly create parents.
pub(crate) enum EdaExport {
    Fabrication,
    GridReview,
    Active { create_missing_parents: bool },
}

enum BoardSource {
    Authored(Box<EdaBoardDocument>),
    Grid(Box<EdaStudioState>),
}

struct GeneratedBundle {
    message: String,
    /// Only the artifacts registered by the provider, paired with their URI.
    registered_files: Vec<(String, String)>,
}

impl BoardSource {
    fn generate(&mut self, staged: &Path, dir: &Path) -> Result<GeneratedBundle, String> {
        match self {
            Self::Authored(board) => {
                let result = board.export_fab_bundle(staged)?;
                let message = format!(
                    "Fab bundle {} ({} files, manifest={})",
                    dir.display(),
                    result.bundle_files.len(),
                    &result.manifest_sha256[..12]
                );
                let registered_files = result
                    .bundle_files
                    .into_iter()
                    .filter(|name| {
                        !matches!(
                            name.as_str(),
                            FAB_BUNDLE_BOARD_FILE | FAB_BUNDLE_MANIFEST_FILE
                        )
                    })
                    .map(|name| {
                        let uri = format!("eda://boards/{}/{name}", board.name);
                        (name, uri)
                    })
                    .collect();
                Ok(GeneratedBundle {
                    message,
                    registered_files,
                })
            }
            Self::Grid(grid) => {
                validate(grid)?;
                bundle(grid, staged, false)?;
                let registered_files = [
                    ("top.gbr", "main_top.gbr"),
                    ("bottom.gbr", "main_bottom.gbr"),
                    ("holes.drl", "main.drl"),
                ]
                .into_iter()
                .map(|(name, asset)| (name.into(), format!("eda://boards/{asset}")))
                .collect();
                Ok(GeneratedBundle {
                    message: format!("Review bundle {}", dir.display()),
                    registered_files,
                })
            }
        }
    }

    fn register(&mut self, doc: &mut LiveDocument) -> Result<String, String> {
        match self {
            Self::Authored(board) => execute_real_eda_board_fab_package(board, doc).map(|r| r.0),
            Self::Grid(grid) => execute_real_eda_gerber(grid, doc).map(|r| r.0),
        }
    }
}

fn layer(name: &str) -> Result<u8, String> {
    match name {
        "top" => Ok(0),
        "bottom" => Ok(1),
        _ => Err("Expected top or bottom".into()),
    }
}
fn revision(eda: &EdaStudioState) -> String {
    sha256_hex(format!("{}{}", bits(&eda.top_copper), bits(&eda.bottom_copper)).as_bytes())
}

impl DesktopStudioApp {
    /// The PCB copper differs from the board last saved or opened.
    pub(crate) fn eda_copper_dirty(&self) -> bool {
        let saved = self
            .saved_copper
            .clone()
            .unwrap_or_else(|| revision(&EdaStudioState::default()));
        revision(&self.workspace.interactive.eda) != saved
    }

    pub fn eda_board_doc(&self) -> Option<&EdaBoardDocument> {
        self.eda_board_doc.as_ref()
    }

    pub fn eda_board_doc_mut(&mut self) -> Option<&mut EdaBoardDocument> {
        self.eda_board_doc.as_mut()
    }

    pub fn set_eda_board_doc(&mut self, doc: Option<EdaBoardDocument>) {
        self.replace_eda_board_doc(doc, false);
    }

    pub(crate) fn replace_eda_board_doc(
        &mut self,
        doc: Option<EdaBoardDocument>,
        opened_in_ui: bool,
    ) {
        self.eda_board_doc = doc;
        self.eda_authoring.reset_session();
        self.reset_board_history(opened_in_ui);
    }

    pub(crate) fn showing_eda(&self) -> bool {
        self.active_studio == StudioId::Eda
            && self.workspace.active_mode == StudioMode::Eda
            && self.playtest.is_none()
    }

    pub(crate) fn publish_eda_bundle(
        &mut self,
        dir: &Path,
        request: EdaExport,
    ) -> Result<String, String> {
        self.publish_eda_with(dir, request, |_, source, doc| source.register(doc))
    }

    fn publish_eda_with(
        &mut self,
        dir: &Path,
        request: EdaExport,
        register: impl FnOnce(&Path, &mut BoardSource, &mut LiveDocument) -> Result<String, String>,
    ) -> Result<String, String> {
        if !self.showing_eda() {
            return Err("Switch to EDA before editing the board".into());
        }
        let (authored, parents) = match request {
            EdaExport::Fabrication => (true, false),
            EdaExport::GridReview => (false, false),
            EdaExport::Active {
                create_missing_parents,
            } => (self.eda_board_doc.is_some(), create_missing_parents),
        };
        let check_direct = || {
            if !matches!(request, EdaExport::Active { .. }) && target_exists(dir) {
                return Err(format!("Choose a new bundle directory: {}", dir.display()));
            }
            Ok(())
        };
        check_direct()?;
        let mut source = if authored {
            BoardSource::Authored(Box::new(
                self.eda_board_doc
                    .clone()
                    .ok_or("No active .bspcb2 board document")?,
            ))
        } else {
            BoardSource::Grid(Box::new(self.workspace.interactive.eda.clone()))
        };
        let (message, db, uri) = write_folder_staged(dir, parents, |staged| {
            let bundle = source.generate(staged, dir)?;
            // Providers upsert records and queue subscriber events. Keep both
            // private along with the DRC and fabrication reports until rename.
            let mut doc = LiveDocument::new();
            doc.db = self.workspace.context.doc.db.clone();
            let uri = register(staged, &mut source, &mut doc)?;
            for (name, key) in bundle.registered_files {
                let record = doc
                    .db
                    .get_by_uri(&key)
                    .ok_or_else(|| format!("Missing board asset: {key}"))?;
                check_board_file(staged, &name, &record.payload)?;
            }
            check_direct()?;
            Ok((bundle.message, doc.db, uri))
        })?;
        // No fallible work after publication. Leave unrelated document
        // state, subscriptions and the other board's history intact.
        self.workspace.context.doc.db = db;
        self.workspace.context.selected_uri = Some(uri);
        match source {
            BoardSource::Authored(doc) => self.eda_board_doc = Some(*doc),
            BoardSource::Grid(grid) => self.workspace.interactive.eda = *grid,
        }
        Ok(message)
    }

    fn eda_doc_command(&mut self, line: &str, interactive: bool) -> Result<String, String> {
        let (cmd, arg) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(a, b)| (a, b.trim()));
        let words: Vec<_> = line.split_whitespace().collect();
        let answer = match words.as_slice() {
            ["query", "eda_doc"] => match &self.eda_board_doc {
                Some(doc) => doc.summary_line(),
                None => "BSPCB2 none".to_string(),
            },
            ["eda_doc_new_reference"] => {
                let doc = EdaBoardDocument::reference_regulator_sensor_board()?;
                let summary = doc.summary_line();
                self.eda_board_doc = Some(doc);
                self.eda_authoring.reset_session();
                summary
            }
            ["eda_doc_erc"] => {
                let doc = self
                    .eda_board_doc
                    .as_mut()
                    .ok_or("No active .bspcb2 board document")?;
                doc.run_erc()?;
                format!("ERC OK ({})", doc.name)
            }
            ["eda_doc_route"] => {
                let doc = self
                    .eda_board_doc
                    .as_mut()
                    .ok_or("No active .bspcb2 board document")?;
                let summary = doc.route()?;
                format!(
                    "Routed {}/{} nets ({} traces, {} vias, {:.2} mm)",
                    summary.routed_nets,
                    summary.total_nets,
                    summary.trace_segment_count,
                    summary.via_count,
                    summary.total_wirelength_mm
                )
            }
            ["eda_doc_drc"] => {
                let doc = self
                    .eda_board_doc
                    .as_mut()
                    .ok_or("No active .bspcb2 board document")?;
                let report = doc.run_drc()?;
                format!(
                    "DRC {} ({} violations, {}/{} nets)",
                    if report.passed { "PASS" } else { "FAIL" },
                    report.violations.len(),
                    report.routed_nets,
                    report.total_nets
                )
            }
            ["eda_doc_clear"] => {
                let doc = self
                    .eda_board_doc
                    .as_mut()
                    .ok_or("No active .bspcb2 board document")?;
                doc.clear_routing();
                format!("Cleared routing ({})", doc.name)
            }
            ["eda_doc_save", ..] => {
                if arg.is_empty() {
                    return Err("Expected eda_doc_save PATH".into());
                }
                let doc = self
                    .eda_board_doc
                    .as_ref()
                    .ok_or("No active .bspcb2 board document")?;
                let path = PathBuf::from(arg);
                doc.save_new(&path)?;
                self.mark_eda_doc_saved();
                format!("Saved {}", path.display())
            }
            ["eda_doc_open", ..] => {
                if arg.is_empty() {
                    return Err("Expected eda_doc_open PATH".into());
                }
                let path = Path::new(arg);
                if interactive {
                    self.open_eda_board(path)?;
                    return Ok(self.mode_status.clone());
                }
                let doc = EdaBoardDocument::open(path)?;
                let name = doc.name.clone();
                self.set_eda_board_doc(Some(doc));
                self.mark_eda_doc_saved();
                format!("Opened {name} from {}", path.display())
            }
            ["eda_doc_export", ..] => {
                if arg.is_empty() {
                    return Err("Expected eda_doc_export DIR".into());
                }
                self.publish_eda_bundle(Path::new(arg), EdaExport::Fabrication)?
            }
            ["eda_doc_verify", ..] => {
                if arg.is_empty() {
                    return Err("Expected eda_doc_verify DIR".into());
                }
                let dir = PathBuf::from(arg);
                let res = verify_fab_bundle(&dir)?;
                format!(
                    "Verified fab bundle {} ({} files, drc={}, silk_over_pad={}, mask_bridge={})",
                    dir.display(),
                    res.verified_files,
                    res.drc_violations,
                    res.fab_report.silk_over_pad_violations,
                    res.fab_report.mask_bridge_violations
                )
            }
            _ => match crate::eda_authoring::try_handle_eda_doc_command(self, &words) {
                Some(result) => result?,
                None => return Err(format!("Unknown EDA board document command `{cmd}`")),
            },
        };
        self.mode_status = answer.clone();
        Ok(answer)
    }

    pub(crate) fn eda_command(&mut self, line: &str) -> Result<String, String> {
        self.eda_command_from(line, true)
    }

    pub(crate) fn eda_command_from(
        &mut self,
        line: &str,
        interactive: bool,
    ) -> Result<String, String> {
        if !self.showing_eda() {
            return Err("Switch to EDA before editing the board".into());
        }
        let first_word = line.split_whitespace().next().unwrap_or("");
        if first_word.starts_with("eda_doc_") || line.trim() == "query eda_doc" {
            return self.eda_doc_command(line, interactive);
        }
        let eda = &mut self.workspace.interactive.eda;
        validate(eda)?;
        let (cmd, arg) = line
            .split_once(char::is_whitespace)
            .map_or((line, ""), |(a, b)| (a, b.trim()));
        let words: Vec<_> = line.split_whitespace().collect();
        let answer = match words.as_slice() {
            ["query", "eda"] => {
                let count = execute_real_eda_drc(eda)?;
                format!(
                    "HEADER2 layer={} drc={} copper_sha256={}",
                    if eda.active_layer == 0 {
                        "top"
                    } else {
                        "bottom"
                    },
                    count,
                    revision(eda)
                )
            }
            ["eda_route", net, side] => {
                let row = match *net {
                    "vcc" => 2,
                    "gnd" => 7,
                    _ => return Err("Expected vcc or gnd".into()),
                };
                eda.active_layer = layer(side)?;
                for (i, grid) in [&mut eda.top_copper, &mut eda.bottom_copper]
                    .into_iter()
                    .enumerate()
                {
                    let lane = &mut grid[row * 16..(row + 1) * 16];
                    lane.fill(false);
                    if i == eda.active_layer as usize {
                        lane[3..13].fill(true);
                    }
                }
                eda.last_gerber_bytes = 0;
                let count = execute_real_eda_drc(eda)?;
                format!("{net} on {side}, DRC {count}")
            }
            ["eda_save" | "eda_open" | "eda_export" | "eda_verify", ..] => {
                let file = folder_or_file(arg, cmd)?;
                match cmd {
                    "eda_save" => {
                        write_new(&file, &encode(eda)?)?;
                        self.saved_copper = Some(revision(eda));
                        format!("Saved {}", file.display())
                    }
                    "eda_open" => {
                        let saved = self
                            .saved_copper
                            .clone()
                            .unwrap_or_else(|| revision(&EdaStudioState::default()));
                        if revision(eda) != saved {
                            return Err("Save the changed board before opening another".into());
                        }
                        *eda = decode(&file)?;
                        self.saved_copper = Some(revision(eda));
                        self.reset_opened_grid_history();
                        format!("Opened {}", file.display())
                    }
                    "eda_export" => self.publish_eda_bundle(&file, EdaExport::GridReview)?,
                    _ => {
                        bundle(eda, &file, true)?;
                        format!("Verified {}", file.display())
                    }
                }
            }
            _ => {
                let action = match words.as_slice() {
                    ["eda_layer", side] => {
                        eda.active_layer = layer(side)?;
                        self.mode_status = format!("Layer {side}");
                        return Ok(self.mode_status.clone());
                    }
                    ["eda_toggle", x, y] => ModeUiAction::EdaToggleCell {
                        gx: x.parse().map_err(error)?,
                        gy: y.parse().map_err(error)?,
                    },
                    ["eda_clear"] => ModeUiAction::EdaClearTraces,
                    ["eda_drc"] => ModeUiAction::EdaRunDrc,
                    _ => return Err("Unknown EDA command".into()),
                };
                self.execute_mode_ui_action(action)?;
                return Ok(self.mode_status.clone());
            }
        };
        self.mode_status = answer.clone();
        Ok(answer)
    }
}

pub(crate) fn present(fb: &mut StudioFramebuffer, eda: &EdaStudioState, status: &str) {
    let (left, top, w, h) = VIEWPORT_RECT;
    fb.fill_rect(left, top, w, h, rgb(15, 20, 29));
    let white = rgb(221, 231, 245);
    let accent = rgb(101, 216, 228);
    fb.draw_text(380, 120, 2, "HEADER CONTINUITY / 2 LAYERS", white);
    let board = match build_eda_pcb_board(eda) {
        Ok(board) => board,
        Err(e) => {
            fb.draw_text(380, 174, 1, &e, accent);
            return;
        }
    };
    let Ok(pads) = board.resolved_pads() else {
        return;
    };
    fb.draw_text(380,154,1,"39.10 x 23.86 mm    /    Both layers viewed from above    /    +Y up    /    4 plated holes",white);
    for (layer, label, origin, color) in [
        (Layer::TopCopper, "TOP COPPER", 388, rgb(246, 153, 85)),
        (
            Layer::BottomCopper,
            "BOTTOM COPPER",
            828,
            rgb(102, 186, 239),
        ),
    ] {
        let x = |a: f64| origin + (a * 10.).round() as i32;
        let y = |b: f64| 238 + ((board.height_mm - b) * 10.).round() as i32;
        let active = matches!(
            (eda.active_layer, layer),
            (0, Layer::TopCopper) | (1, Layer::BottomCopper)
        );
        fb.draw_text(origin, 205, 2, label, if active { accent } else { white });
        if active {
            fb.draw_text(origin + 310, 210, 1, "EDITING", accent);
        }
        fb.fill_rect(
            origin,
            238,
            x(board.width_mm) - origin,
            y(0.) - 238,
            rgb(30, 72, 67),
        );
        for trace in board.traces.iter().filter(|t| t.layer == layer) {
            let px = x(trace.start[0]);
            let py = y(trace.start[1]);
            let radius = (trace.width_mm * 5.).round() as i32;
            fb.fill_rounded_rect(
                px - radius,
                py - radius,
                x(trace.end[0]) - px + 2 * radius,
                2 * radius,
                radius,
                color,
            );
        }
        for pad in &pads {
            let px = x(pad.x_mm);
            let py = y(pad.y_mm);
            fb.fill_rounded_rect(px - 7, py - 7, 14, 14, 7, rgb(255, 212, 122));
            fb.fill_rounded_rect(px - 3, py - 3, 7, 7, 3, rgb(15, 20, 29));
            fb.draw_text(
                px - 18,
                py - 25,
                1,
                &format!("{}.{}", pad.pin_ref.refdes, pad.pin_ref.pin),
                white,
            );
        }
    }
    fb.draw_text(
        380,
        502,
        1,
        &format!("Copper revision   {}", revision(eda)),
        white,
    );
    fb.draw_text(
        380,
        531,
        1,
        "Use direct lanes on rows 2 and 7. Incomplete or floating runs block the review bundle.",
        white,
    );
    fb.draw_text(380,553,1,"Quick saves are in scratch. Use eda_save PATH to retain a project. External checks pending.",white);
    let mut chars = status.chars();
    for row in 0..3 {
        let line: String = chars.by_ref().take(138).collect();
        fb.draw_text(380, 588 + row * 16, 1, &line, accent);
    }
}

#[cfg(test)]
mod publication_tests {
    use super::*;
    use crate::eda_board_doc::FAB_BUNDLE_GTL;
    use asset_db::{AssetDb, AssetKind, SubscriberId};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Export {
        root: PathBuf,
        app: DesktopStudioApp,
        primary: String,
        subscriber: SubscriberId,
        previous: AssetDb,
        board: Option<EdaBoardDocument>,
        grid: EdaStudioState,
    }

    impl Drop for Export {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    impl Export {
        fn new(authored: bool) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "eda-export-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let mut app = DesktopStudioApp::new_cpu_preview();
            app.select_studio(StudioId::Eda);
            let primary = if authored {
                let mut doc = EdaBoardDocument::reference_regulator_sensor_board().unwrap();
                doc.route().unwrap();
                let uri = format!("eda://boards/{}/{FAB_BUNDLE_GTL}", doc.name);
                app.set_eda_board_doc(Some(doc));
                uri
            } else {
                "eda://boards/main_top.gbr".to_string()
            };
            let db = &mut app.workspace.context.doc.db;
            db.upsert(
                &primary,
                AssetKind::Generic,
                b"previous output".to_vec(),
                Default::default(),
            );
            let subscriber = db.subscribe("board exports", None);
            // Leave an unrelated notification pending across the failed export.
            db.upsert(
                "project://notes",
                AssetKind::Generic,
                b"notes".to_vec(),
                Default::default(),
            );
            app.workspace.context.selected_uri = Some("project://notes".into());
            let previous = db.clone();
            let board = app.eda_board_doc().cloned();
            let grid = app.workspace.interactive.eda.clone();
            Self {
                root,
                app,
                primary,
                subscriber,
                previous,
                board,
                grid,
            }
        }

        fn assert_unchanged(&mut self) {
            assert_eq!(self.app.eda_board_doc(), self.board.as_ref());
            let grid = &self.app.workspace.interactive.eda;
            assert_eq!(encode(grid).unwrap(), encode(&self.grid).unwrap());
            assert_eq!(grid.drc_summary, self.grid.drc_summary);
            assert_eq!(grid.drc_engine, self.grid.drc_engine);
            assert_eq!(grid.drc_violations, self.grid.drc_violations);
            assert_eq!(grid.last_gerber_bytes, self.grid.last_gerber_bytes);
            let context = &mut self.app.workspace.context;
            assert_eq!(context.selected_uri.as_deref(), Some("project://notes"));
            assert!(context.doc.db.records().eq(self.previous.records()));
            let pending = self.previous.drain_events(self.subscriber);
            assert_eq!(pending.len(), 1);
            assert_eq!(context.doc.db.drain_events(self.subscriber), pending);
        }

        fn retry(&mut self, dir: &Path, chooser: bool) {
            if chooser {
                self.app.export_eda_gerber_to_folder(dir, false).unwrap();
            } else {
                let cmd = if self.board.is_some() {
                    "eda_doc_export"
                } else {
                    "eda_export"
                };
                self.app
                    .eda_command(&format!("{cmd} {}", dir.display()))
                    .unwrap();
            }
            let context = &mut self.app.workspace.context;
            assert_eq!(context.selected_uri.as_ref(), Some(&self.primary));
            let db = &mut context.doc.db;
            let current = db.get_by_uri(&self.primary).unwrap();
            let previous = self.previous.get_by_uri(&self.primary).unwrap();
            assert_eq!(current.id, previous.id);
            assert_eq!(current.version, previous.version + 1);
            assert_eq!(
                db.get_by_uri("project://notes"),
                self.previous.get_by_uri("project://notes")
            );
            let events = db.drain_events(self.subscriber);
            assert_eq!(events.len(), if self.board.is_some() { 13 } else { 3 });
            for event in events {
                let name = match event.uri.rsplit('/').next().unwrap() {
                    "main_top.gbr" => "top.gbr",
                    "main_bottom.gbr" => "bottom.gbr",
                    "main.drl" => "holes.drl",
                    name => name,
                };
                assert_eq!(
                    db.get(event.id).unwrap().payload.as_slice(),
                    fs::read(dir.join(name)).unwrap()
                );
            }
            if let Some(doc) = self.app.eda_board_doc() {
                assert!(doc.last_drc_report.as_ref().unwrap().passed);
                assert_eq!(verify_fab_bundle(dir).unwrap().drc_violations, 0);
            } else {
                let grid = &mut self.app.workspace.interactive.eda;
                assert!(grid.last_gerber_bytes > 0);
                bundle(grid, dir, true).unwrap();
            }
        }
    }

    #[test]
    fn chooser_conflicts_after_registration_preserve_the_competing_file_and_previous_assets() {
        for authored in [true, false] {
            for existing_empty in [true, false] {
                let mut export = Export::new(authored);
                let dir = export.root.join("package");
                let conflict = if existing_empty {
                    fs::create_dir(&dir).unwrap();
                    dir.join("another writer")
                } else {
                    dir.clone()
                };
                let request = EdaExport::Active {
                    create_missing_parents: false,
                };
                let error = export
                    .app
                    .publish_eda_with(&dir, request, |staged, source, doc| {
                        assert!(staged.join("manifest.txt").is_file());
                        let uri = source.register(doc)?;
                        assert_eq!(uri, export.primary);
                        assert_ne!(doc.db.get_by_uri(&uri), export.previous.get_by_uri(&uri));
                        fs::write(&conflict, b"concurrent output").unwrap();
                        Ok(uri)
                    })
                    .unwrap_err();
                assert!(
                    error.contains("Failed to write folder")
                        || error.contains("Failed to replace folder"),
                    "{error}"
                );
                assert_eq!(fs::read(&conflict).unwrap(), b"concurrent output");
                assert_eq!(fs::read_dir(&export.root).unwrap().count(), 1);
                fs::remove_file(conflict).unwrap();
                if existing_empty {
                    assert!(fs::read_dir(&dir).unwrap().next().is_none());
                }
                export.assert_unchanged();
                export.retry(&dir, true);
            }
        }
    }

    #[test]
    fn direct_registration_fails_drc_after_valid_files_are_generated() {
        for authored in [true, false] {
            let mut export = Export::new(authored);
            let dir = export.root.join("direct");
            let request = if authored {
                EdaExport::Fabrication
            } else {
                EdaExport::GridReview
            };
            let mut reached_registration = false;
            let error = export
                .app
                .publish_eda_with(&dir, request, |staged, source, doc| {
                    assert!(!dir.try_exists().unwrap());
                    // Break the private input only after a complete, verified stage.
                    // The production registrar must actually fail its second DRC.
                    match source {
                        BoardSource::Authored(board) => {
                            assert_eq!(verify_fab_bundle(staged).unwrap().drc_violations, 0);
                            board.clear_routing();
                        }
                        BoardSource::Grid(grid) => {
                            bundle(grid, staged, true).unwrap();
                            grid.top_copper.fill(false);
                        }
                    }
                    reached_registration = true;
                    source.register(doc)
                })
                .unwrap_err();
            assert!(reached_registration && error.contains("DRC"), "{error}");
            assert!(fs::read_dir(&export.root).unwrap().next().is_none());
            export.assert_unchanged();
            export.retry(&dir, false);
        }
    }

    #[test]
    fn direct_export_rejects_successful_registration_of_different_copper() {
        let mut export = Export::new(false);
        let dir = export.root.join("different");
        let error = export
            .app
            .publish_eda_with(&dir, EdaExport::GridReview, |staged, source, doc| {
                let BoardSource::Grid(grid) = source else {
                    panic!("expected grid")
                };
                let grid = grid.as_mut();
                bundle(grid, staged, true).unwrap();
                std::mem::swap(&mut grid.top_copper, &mut grid.bottom_copper);
                let uri = source.register(doc)?;
                assert_ne!(doc.db.get_by_uri(&uri), export.previous.get_by_uri(&uri));
                Ok(uri)
            })
            .unwrap_err();
        assert!(
            error.contains("Stale or different board file: top.gbr"),
            "{error}"
        );
        assert!(fs::read_dir(&export.root).unwrap().next().is_none());
        export.assert_unchanged();
        export.retry(&dir, false);
    }
}
