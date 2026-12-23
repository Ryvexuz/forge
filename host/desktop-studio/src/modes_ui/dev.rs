//! Development workspace inspector drawing.

use super::*;

pub(super) fn render_dev_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let dev = &view.interactive.dev;
    draw_button(fb, DEV_BUILD_DEBUG, "BUILD + DEBUG", accent, false);
    draw_button(fb, DEV_DIFF, "GIT DIFF", accent, false);
    draw_button(fb, DEV_BOOKMARK, "BOOKMARK", accent, false);
    draw_button(fb, DEV_REOPEN, "REOPEN", accent, false);
    draw_button(fb, DEV_GOTO_DEF, "GO TO DEF", accent, false);
    draw_button(fb, DEV_RENAME, "RENAME TO FIND", accent, false);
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
