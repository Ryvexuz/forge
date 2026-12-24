//! Command palette and job overlays. Hit testing stays with the shared layout.

use super::*;
use crate::jobs_panel::{BackgroundSetting, JobPhase};

fn overlay_frame(fb: &mut StudioFramebuffer, header: &str, title: &str) {
    let r = OVERLAY_RECT;
    fb.fill_rounded_rect(r.x, r.y, r.w, r.h, 12, rgb(25, 34, 49));
    fb.stroke_rounded_rect(r.x, r.y, r.w, r.h, 12, rgb(42, 50, 68));
    fb.draw_text(324, 122, 1, header, OVERLAY_ACCENT);
    fb.draw_text(324, 138, 2, title, OVERLAY_INK);
}

/// The end of `text`, which is where typing happens.
fn tail(text: &str, max_chars: usize) -> String {
    let skip = text.chars().count().saturating_sub(max_chars);
    if skip == 0 {
        text.to_string()
    } else {
        format!("...{}", text.chars().skip(skip + 3).collect::<String>())
    }
}

/// Draws the command palette over the current frame.
pub fn render_command_palette(
    fb: &mut StudioFramebuffer,
    palette: &CommandPaletteState,
    status: &str,
) {
    overlay_frame(
        fb,
        "B R O A D S W O R D    /    C O M M A N D S",
        "Command palette",
    );
    fb.fill_rect(324, 164, 632, 26, rgb(13, 19, 30));
    let typed = match palette.argument_entry() {
        Some((verb, args)) => format!("{verb} {}_", tail(args, 60)),
        None => format!("> {}_", tail(palette.query(), 80)),
    };
    fb.draw_text(334, 173, 1, &typed, OVERLAY_INK);

    if palette.argument_entry().is_none() {
        let results = palette.results();
        if results.is_empty() {
            fb.draw_text(334, 204, 1, "No matching command", OVERLAY_MUTED);
        }
        let first = first_visible(palette.selected(), results.len(), PALETTE_ROWS);
        for (row, (index, item)) in results
            .iter()
            .enumerate()
            .skip(first)
            .take(PALETTE_ROWS)
            .enumerate()
        {
            let r = palette_row_rect(row);
            let selected = index == palette.selected();
            if selected {
                fb.fill_rounded_rect(r.x, r.y, r.w, r.h, 4, rgb(42, 58, 84));
            }
            let name_color = if selected || item.recent {
                OVERLAY_ACCENT
            } else {
                OVERLAY_INK
            };
            fb.draw_text(r.x + 10, r.y + 7, 1, &truncate(item.name, 30), name_color);
            let mut summary_chars = 54;
            if let Some(hotkey) = &item.hotkey {
                let w = fb.measure_text_w(hotkey, 1);
                fb.draw_text(r.x + r.w - 10 - w, r.y + 7, 1, hotkey, OVERLAY_ACCENT);
                summary_chars = 40;
            }
            fb.draw_text(
                r.x + 230,
                r.y + 7,
                1,
                &truncate(item.summary, summary_chars),
                OVERLAY_MUTED,
            );
        }
    }
    if let Some(hint) = palette.usage_hint() {
        fb.draw_text(324, 544, 1, &truncate(&hint, 88), OVERLAY_INK);
    }
    fb.draw_text(
        324,
        564,
        1,
        &truncate(&palette.key_hint(), 88),
        OVERLAY_MUTED,
    );
    render_overlay_status(fb, status);
}

/// The full status line. The studio panels cut it at 44 characters.
fn render_overlay_status(fb: &mut StudioFramebuffer, status: &str) {
    let color = if status.contains("failed: ") {
        OVERLAY_ERROR
    } else {
        rgb(142, 222, 168)
    };
    let chars: Vec<char> = status
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    for (line, part) in chars.chunks(88).take(2).enumerate() {
        let part: String = part.iter().collect();
        fb.draw_text(324, 584 + line as i32 * 14, 1, &part, color);
    }
}

/// Draws the jobs, artifacts, files and document run panel over the current
/// frame. `live_verb` is what "run on this document" runs, if anything.
pub fn render_jobs_panel(
    fb: &mut StudioFramebuffer,
    panel: &JobsPanelState,
    studio: StudioId,
    live_verb: Option<&str>,
    status: &str,
) {
    overlay_frame(
        fb,
        "B R O A D S W O R D    /    D O C U M E N T",
        "Jobs and artifacts",
    );
    let on_jobs = panel.active_tab() == JobsPanelTab::Jobs;
    let jobs = panel.jobs_summary();
    let accent = OVERLAY_ACCENT;
    if let Some(setting) = panel.background() {
        let label = match setting {
            BackgroundSetting::Off => "Background jobs off",
            BackgroundSetting::On => "Background jobs on",
            BackgroundSetting::ImportsOnly => "Mesh imports on   Other actions off",
            BackgroundSetting::ActionsOnly => "Mesh imports off   Other actions on",
        };
        fb.draw_text(610, 141, 1, label, OVERLAY_MUTED);
    }
    draw_button(
        fb,
        JOBS_TAB_BTN,
        &format!("JOBS {}", jobs.total),
        accent,
        on_jobs,
    );
    draw_button(
        fb,
        ARTIFACTS_TAB_BTN,
        &format!("ARTIFACTS {}", panel.artifacts().len()),
        accent,
        !on_jobs,
    );
    draw_button(fb, JOBS_REFRESH_BTN, "REFRESH [R]", accent, false);
    draw_button(fb, JOBS_VERIFY_BTN, "VERIFY [V]", accent, false);
    let can_cancel = panel.can_cancel_selected();
    draw_button(fb, JOBS_CANCEL_BTN, "CANCEL [C]", accent, can_cancel);
    draw_button(fb, JOBS_CLOSE_BTN, "CLOSE", accent, false);

    let (total, selected) = jobs_panel_rows(panel);
    if total == 0 {
        let text = if on_jobs {
            "No background jobs"
        } else {
            "No artifacts recorded in this project"
        };
        fb.draw_text(334, 204, 1, text, OVERLAY_MUTED);
    }
    let first = first_visible(selected.unwrap_or(0), total, JOBS_PANEL_ROWS);
    for row in 0..JOBS_PANEL_ROWS.min(total) {
        let index = first + row;
        let r = jobs_panel_row_rect(row);
        if selected == Some(index) {
            fb.fill_rounded_rect(r.x, r.y, r.w, r.h, 4, rgb(42, 58, 84));
        }
        let (name, state, detail, bad) = if on_jobs {
            let job = &panel.jobs()[index];
            let phase = panel
                .job_phase(job.job_id)
                .expect("visible job has a phase");
            let state = if phase == JobPhase::Running {
                format!("Running {}%", job.progress_percent())
            } else {
                phase.as_str().to_string()
            };
            (
                format!("#{} {}", job.job_id, job.label),
                state,
                if matches!(phase, JobPhase::Published | JobPhase::Cancelled) {
                    String::new()
                } else {
                    job.stage.clone()
                },
                phase == JobPhase::Failed,
            )
        } else {
            let artifact = &panel.artifacts()[index];
            let checked = if artifact.verified_hash {
                ", hash checked"
            } else {
                ""
            };
            (
                artifact.path.clone(),
                artifact.status.as_str().to_string(),
                format!("{} B{checked}", artifact.display_bytes()),
                !artifact.is_present(),
            )
        };
        let state_color = if bad { OVERLAY_ERROR } else { accent };
        fb.draw_text(r.x + 10, r.y + 6, 1, &truncate(&name, 44), OVERLAY_INK);
        fb.draw_text(r.x + 330, r.y + 6, 1, &state, state_color);
        fb.draw_text(r.x + 420, r.y + 6, 1, &truncate(&detail, 28), OVERLAY_MUTED);
    }

    fb.draw_text(324, 424, 1, "RUN ON THIS DOCUMENT", accent);
    draw_button(
        fb,
        RUN_ON_DOCUMENT_BTN,
        &live_verb.map_or_else(
            || "Nothing to run in this studio".to_string(),
            |verb| format!("RUN {verb} [D]"),
        ),
        accent,
        live_verb.is_some(),
    );
    fb.draw_text(324, 474, 1, "FILES", accent);
    for button in jobs_panel_buttons(studio) {
        let selected = matches!(
            (button.action, panel.background()),
            (
                ModeUiAction::BackgroundJobs(true),
                Some(BackgroundSetting::On)
            ) | (
                ModeUiAction::BackgroundJobs(false),
                Some(BackgroundSetting::Off)
            )
        );
        draw_button(fb, button.rect, button.label, accent, selected);
    }
    for (index, kind) in file_requests(studio).enumerate() {
        draw_button(fb, path_request_btn(index), kind.title(), accent, false);
    }
    fb.draw_text(
        324,
        567,
        1,
        "Tab jobs or artifacts | Up/Down select | Esc close | F9 toggle",
        OVERLAY_MUTED,
    );
    let cancelling = panel
        .cancelling_publication(status)
        .map(|id| format!("Cancelling job #{id}. Publication blocked."));
    let status = cancelling.as_deref().unwrap_or(status);
    // Keep the selected job's diagnostic visible after refresh or a change of
    // session. Restoration errors end with the path of the retained backup.
    if on_jobs
        && let Some(job) = panel.selected_job()
        && let JobStatus::Failed(reason) = &job.status
    {
        render_overlay_status(fb, &truncate(status, 88));
        let color = match panel.job_phase(job.job_id) {
            Some(JobPhase::Discarded) => accent,
            _ => OVERLAY_ERROR,
        };
        let detail = tail(reason, 88).replace(char::is_control, " ");
        fb.draw_text(324, 598, 1, &detail, color);
    } else {
        render_overlay_status(fb, status);
    }
}
