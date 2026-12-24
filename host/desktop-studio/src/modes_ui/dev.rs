//! Development workspace inspector drawing.

use super::*;
use crate::dev_editor::{RenamePreview, RenameReview, RenameStep};
use crate::viewport::VIEWPORT_RECT;
use semantic_index::RenameVerification;

pub(crate) const RENAME_CANCEL: UiRect = UiRect::new(362, 610, 152, 34);
pub(crate) const RENAME_TOGGLE: UiRect = UiRect::new(528, 610, 200, 34);
pub(crate) const RENAME_ADVANCE: UiRect = UiRect::new(976, 610, 270, 34);
const ROWS: usize = 5;
const ROW_HEIGHT: i32 = 54;
const CHANGES: UiRect = UiRect::new(362, 240, 884, ROW_HEIGHT * ROWS as i32);

fn first_row(view: &RenamePreview) -> usize {
    view.cursor
        .saturating_sub(ROWS / 2)
        .min(view.len().saturating_sub(ROWS))
}

pub(crate) fn rename_row_at(view: &RenamePreview, x: i32, y: i32) -> Option<usize> {
    if !CHANGES.contains(x, y) {
        return None;
    }
    let row = first_row(view) + ((y - CHANGES.y) / ROW_HEIGHT) as usize;
    (row < view.len()).then_some(row)
}

fn tail(text: &str, count: usize) -> String {
    match text.char_indices().rev().nth(count) {
        Some((i, ch)) => format!("...{}", &text[i + ch.len_utf8()..]),
        None => text.to_owned(),
    }
}

pub(crate) fn render_rename(fb: &mut StudioFramebuffer, review: &RenameReview, status: &str) {
    let (x, y, w, h) = VIEWPORT_RECT;
    let text = rgb(226, 235, 247);
    let muted = rgb(171, 190, 211);
    let accent = rgb(129, 218, 186);
    let warning = rgb(253, 206, 120);
    let ink = rgb(18, 23, 33);
    fb.fill_rect(x, y, w, h, ink);
    fb.draw_text(362, 112, 2, "WORKSPACE RENAME", text);
    fb.draw_text(362, 144, 1, &tail(&review.file, 120), muted);
    for (top, label, value, current) in [
        (
            164,
            "CURRENT",
            &review.old,
            matches!(review.step, RenameStep::Current),
        ),
        (
            199,
            "NEW",
            &review.new,
            matches!(review.step, RenameStep::Replacement),
        ),
    ] {
        fb.draw_text(362, top + 10, 1, label, muted);
        fb.fill_rounded_rect(456, top, 790, 28, 4, rgb(28, 37, 52));
        if current {
            fb.stroke_rounded_rect(456, top, 790, 28, 4, accent);
        }
        let mut name = tail(value, 103);
        if current {
            name.push('|');
        }
        fb.draw_text(468, top + 10, 1, &name, text);
    }
    let next = match &review.step {
        RenameStep::Planning(job) => {
            let (fraction, stage) = job.stage();
            fb.draw_text(362, 264, 1, "Planning the rename in the background.", text);
            fb.draw_text(362, 292, 1, &tail(&stage, 120), text);
            fb.fill_rounded_rect(362, 320, 884, 10, 4, rgb(28, 37, 52));
            let done = (884.0 * fraction.clamp(0.0, 1.0)) as i32;
            fb.fill_rect(362, 320, done, 10, accent);
            fb.draw_text(362, 348, 1, "No file is written until you confirm.", muted);
            "WORKING"
        }
        RenameStep::Current | RenameStep::Replacement | RenameStep::Unverified(_) => {
            for (i, line) in [
                "Enter the exact name at the cursor, then type its replacement.",
                "Studio can rename a function, a struct or a method, resolved by rust-analyzer.",
                "A use it cannot resolve, or an existing destination name, refuses the rename.",
                "Comments and string literals stay unchanged.",
                "Preview the workspace changes before writing any file.",
            ]
            .iter()
            .enumerate()
            {
                fb.draw_text(362, 264 + i as i32 * 28, 1, line, text);
            }
            match review.step {
                RenameStep::Current => "NEXT / ENTER",
                RenameStep::Unverified(_) => "SYNTAX-ONLY PREVIEW / ENTER",
                _ => "PREVIEW / ENTER",
            }
        }
        RenameStep::Preview(view) => {
            let first = first_row(view);
            for i in first..(first + ROWS).min(view.len()) {
                let row = view.row(i);
                let top = CHANGES.y + (i - first) as i32 * ROW_HEIGHT;
                if i == view.cursor {
                    fb.fill_rounded_rect(
                        CHANGES.x,
                        top,
                        CHANGES.w,
                        ROW_HEIGHT - 2,
                        4,
                        rgb(43, 59, 75),
                    );
                }
                let mark = if row.definition {
                    "DEF"
                } else if row.checked {
                    "[x]"
                } else {
                    "[ ]"
                };
                let location = format!(
                    "{mark}   {}:{}:{}  ({}/{})",
                    tail(row.path, 87),
                    row.line,
                    row.column,
                    i + 1,
                    view.len()
                );
                fb.draw_text(
                    372,
                    top + 5,
                    1,
                    &location,
                    if i == view.cursor { warning } else { text },
                );
                let before = tail(row.prefix, 40);
                let after: String = row.suffix.chars().take(40).collect();
                let old = format!("- {before}{}{after}", review.old);
                let new = format!("+ {before}{}{after}", review.new);
                fb.draw_text(
                    386,
                    top + 20,
                    1,
                    &truncate(&old, 119),
                    if row.checked {
                        rgb(245, 150, 139)
                    } else {
                        muted
                    },
                );
                if row.checked {
                    fb.draw_text(386, top + 35, 1, &truncate(&new, 119), accent);
                } else {
                    fb.draw_text(386, top + 35, 1, "Keep this occurrence", muted);
                }
            }
            let note = match view.verification() {
                RenameVerification::Analyzer => {
                    "Resolved by rust-analyzer. Skipping a listed use can break the build."
                }
                RenameVerification::SyntaxOnly => {
                    "SYNTAX ONLY, NOT VERIFIED. Matched by name: check every change."
                }
            };
            fb.draw_text(362, 525, 1, note, warning);
            draw_button(fb, RENAME_TOGGLE, "TOGGLE / SPACE", accent, false);
            if view.confirming {
                "APPLY SELECTED / ENTER"
            } else {
                "CONFIRM SELECTION / ENTER"
            }
        }
    };
    for (i, line) in status
        .chars()
        .take(360)
        .collect::<Vec<_>>()
        .chunks(120)
        .enumerate()
    {
        fb.draw_text(
            362,
            548 + i as i32 * 17,
            1,
            &line.iter().collect::<String>(),
            text,
        );
    }
    draw_button(fb, RENAME_CANCEL, "CANCEL / ESC", accent, false);
    draw_button(fb, RENAME_ADVANCE, next, accent, true);
}

pub(super) fn render_dev_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let dev = &view.interactive.dev;
    if dev.code.rename.is_some() {
        fb.draw_text(32, 148, 1, "RENAME CONTROLS", accent);
        for (i, line) in [
            "ENTER     Continue",
            "BACKSPACE Edit or go back",
            "ESC       Cancel",
            "UP / DOWN Choose a change",
            "SPACE     Include or skip",
            "DEF       Required definition",
        ]
        .iter()
        .enumerate()
        {
            fb.draw_text(32, 177 + i as i32 * 24, 1, line, rgb(211, 223, 238));
        }
        return;
    }
    draw_button(fb, DEV_BUILD_DEBUG, "BUILD + DEBUG", accent, false);
    draw_button(fb, DEV_DIFF, "GIT DIFF", accent, false);
    draw_button(fb, DEV_BOOKMARK, "BOOKMARK", accent, false);
    draw_button(fb, DEV_REOPEN, "REOPEN", accent, false);
    draw_button(fb, DEV_GOTO_DEF, "GO TO DEF", accent, false);
    draw_button(fb, DEV_RENAME, "REVIEW RENAME", accent, false);
    draw_button(fb, DEV_DEAD_CODE, "DEAD CODE (WORKSPACE)", accent, false);
    let crate_name = dev
        .crates
        .get(dev.selected_crate_idx)
        .map(String::as_str)
        .unwrap_or("<not scanned>");
    fb.draw_text(
        32,
        148,
        1,
        &format!("CRATE: {}", truncate(crate_name, 20)),
        rgb(236, 242, 252),
    );
    draw_button(fb, DEV_CRATE_PREV_BTN, "<", accent, false);
    draw_button(fb, DEV_CRATE_NEXT_BTN, ">", accent, false);
    draw_button(fb, DEV_SCAN_BTN, "SCAN", accent, true);

    let file_name = dev
        .files
        .get(dev.selected_file_idx)
        .map(String::as_str)
        .unwrap_or("<none>");
    fb.draw_text(
        32,
        172,
        1,
        &format!("FILE: {}", truncate(file_name, 16)),
        rgb(200, 216, 238),
    );
    draw_button(fb, DEV_SYM_NEXT_BTN, "SYM", rgb(156, 210, 250), true);
    draw_button(
        fb,
        DEV_JMP_ERR_BTN,
        "JMP",
        rgb(242, 140, 108),
        !dev.last_output_lines.is_empty(),
    );
    draw_button(fb, DEV_FILE_PREV_BTN, "<", accent, false);
    draw_button(fb, DEV_FILE_NEXT_BTN, ">", accent, false);

    draw_button(fb, DEV_RUN_CHECK_BTN, "CHK", accent, false);
    draw_button(fb, DEV_RUN_TEST_BTN, "TEST", accent, false);
    draw_button(fb, DEV_RUN_CLIPPY_BTN, "CLIP", accent, false);
    draw_button(
        fb,
        DEV_EDIT_BTN,
        if dev.editing { "DONE" } else { "EDIT" },
        rgb(245, 190, 82),
        dev.editing,
    );
    draw_button(
        fb,
        DEV_SAVE_BTN,
        if dev.dirty { "SAVE*" } else { "SAVE" },
        rgb(96, 224, 152),
        dev.dirty,
    );
    draw_button(
        fb,
        DEV_LOG_BTN,
        if dev.show_output { "SRC" } else { "LOG" },
        rgb(112, 198, 245),
        dev.show_output,
    );
    draw_button(fb, DEV_LINE_UP_BTN, "^", accent, false);
    draw_button(fb, DEV_LINE_DOWN_BTN, "v", accent, false);

    // Source editor or scrollable cargo log box
    let box_border = if dev.show_output {
        rgb(112, 198, 245)
    } else if dev.editing {
        rgb(245, 190, 82)
    } else {
        rgb(44, 54, 72)
    };
    fb.fill_rounded_rect(32, 214, 278, 104, 4, rgb(18, 22, 30));
    fb.stroke_rounded_rect(32, 214, 278, 104, 4, box_border);
    if dev.show_output {
        if dev.last_output_lines.is_empty() {
            fb.draw_text(
                40,
                224,
                1,
                "Run [CHK] or [TEST] to view output",
                rgb(156, 170, 194),
            );
        } else {
            fb.draw_text(
                36,
                218,
                1,
                &truncate(&dev.last_command, 44),
                rgb(138, 206, 248),
            );
            for (i, line) in dev
                .last_output_lines
                .iter()
                .skip(dev.output_scroll)
                .take(8)
                .enumerate()
            {
                let ly = 230 + i as i32 * 11;
                fb.draw_text(36, ly, 1, &truncate(line, 44), rgb(206, 224, 214));
            }
        }
    } else if dev.preview_lines.is_empty() {
        fb.draw_text(
            40,
            224,
            1,
            "Press [SCAN] to browse forge",
            rgb(156, 170, 194),
        );
    } else {
        // Line-number gutter divider inside code view
        fb.fill_rect(57, 215, 1, 102, rgb(42, 52, 70));
        let win_start = dev.cursor_line.saturating_sub(6);
        for (i, line) in dev.preview_lines.iter().take(9).enumerate() {
            let abs_line = win_start + i;
            let is_cur = abs_line == dev.cursor_line;
            let ly = 219 + i as i32 * 11;
            if is_cur {
                fb.fill_rect(34, ly - 1, 274, 10, rgb(36, 46, 62));
            }
            let prefix = if is_cur { ">" } else { " " };
            let rendered_line = if is_cur && dev.editing {
                let mut split = dev.cursor_col.min(line.len());
                while split > 0 && !line.is_char_boundary(split) {
                    split -= 1;
                }
                format!(
                    "{prefix}{:>2} {}|{}",
                    abs_line + 1,
                    &line[..split],
                    &line[split..]
                )
            } else {
                format!("{prefix}{:>2} {line}", abs_line + 1)
            };
            let trimmed = line.trim_start();
            let col = if is_cur && dev.editing {
                rgb(252, 222, 138)
            } else if is_cur {
                rgb(232, 244, 255)
            } else if trimmed.starts_with("//") {
                rgb(122, 168, 134)
            } else if trimmed.starts_with('#') {
                rgb(228, 178, 108)
            } else if trimmed.starts_with("pub ")
                || trimmed.starts_with("fn ")
                || trimmed.starts_with("struct ")
                || trimmed.starts_with("enum ")
                || trimmed.starts_with("impl ")
                || trimmed.starts_with("use ")
                || trimmed.starts_with("mod ")
            {
                rgb(132, 210, 244)
            } else {
                rgb(192, 206, 224)
            };
            fb.draw_text(36, ly, 1, &truncate(&rendered_line, 44), col);
        }
    }

    if let Some(error) = &dev.save_error {
        fb.draw_text(32, 326, 1, &truncate(error, 44), rgb(245, 112, 102));
        return;
    }
    if !dev.can_edit() && !dev.preview_lines.is_empty() && !dev.show_output {
        fb.draw_text(
            32,
            326,
            1,
            "READ ONLY - incomplete source",
            rgb(245, 196, 92),
        );
        return;
    }
    let check_lbl = match dev.last_exit_code {
        Some(0) => format!("EXIT 0 | {}:{}", dev.cursor_line + 1, dev.cursor_col + 1),
        Some(c) => format!("EXIT {c} | {}:{}", dev.cursor_line + 1, dev.cursor_col + 1),
        None => format!(
            "{} | {}:{}",
            if dev.editing {
                "EDIT (CTRL+S/F)"
            } else {
                "IDLE"
            },
            dev.cursor_line + 1,
            dev.cursor_col + 1
        ),
    };
    let check_col = match dev.last_exit_code {
        Some(0) => rgb(104, 224, 138),
        Some(_) => rgb(245, 112, 102),
        None if dev.dirty => rgb(245, 196, 92),
        None => rgb(174, 186, 210),
    };
    fb.draw_text(32, 326, 1, &truncate(&check_lbl, 44), check_col);
}
