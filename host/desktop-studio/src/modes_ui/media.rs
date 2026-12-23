//! Audio sequencer and video timeline drawing.

use super::*;

pub(super) fn render_audio_panel(
    fb: &mut StudioFramebuffer,
    view: &ModePanelView<'_>,
    accent: u32,
) {
    let audio = &view.interactive.audio;
    draw_button(
        fb,
        AUDIO_PLAY_BTN,
        if audio.playing { "STOP" } else { "PLAY" },
        accent,
        audio.playing,
    );
    fb.draw_text(
        100,
        148,
        1,
        &format!("BPM:{:.0}", audio.bpm),
        rgb(236, 242, 252),
    );
    draw_button(fb, AUDIO_BPM_DEC_BTN, "-", accent, false);
    draw_button(fb, AUDIO_BPM_INC_BTN, "+", accent, false);
    draw_button(fb, AUDIO_WAV_BTN, "WAV -> DB", accent, true);

    const TRACK_LABELS: [&str; 4] = ["K", "S", "B", "L"];
    for (track, &lbl) in TRACK_LABELS.iter().enumerate() {
        let py = AUDIO_GRID_Y0 + track as i32 * AUDIO_PAD_PITCH_Y;
        let muted = audio.track_muted[track];
        let mute_rect = audio_track_mute_rect(track);
        fb.fill_rounded_rect(
            mute_rect.x,
            mute_rect.y,
            mute_rect.w,
            mute_rect.h,
            2,
            if muted {
                rgb(172, 56, 56)
            } else {
                rgb(42, 52, 70)
            },
        );
        fb.draw_text(
            32,
            py + 4,
            1,
            if muted { "M" } else { lbl },
            if muted {
                rgb(252, 180, 180)
            } else {
                rgb(184, 198, 222)
            },
        );
        for step in 0..16 {
            let px = AUDIO_GRID_X0 + step as i32 * AUDIO_PAD_PITCH_X;
            let active = audio.steps[track][step];
            let is_playhead = audio.playhead_step == step;
            let fill = if active && is_playhead {
                rgb(245, 248, 255)
            } else if active && muted {
                rgb(86, 62, 72)
            } else if active {
                accent
            } else if is_playhead {
                rgb(64, 78, 102)
            } else if step % 4 == 0 {
                rgb(40, 48, 64)
            } else {
                rgb(30, 36, 48)
            };
            fb.fill_rect(px, py, AUDIO_PAD_W, AUDIO_PAD_H, fill);
            if is_playhead {
                fb.stroke_rounded_rect(px, py, AUDIO_PAD_W, AUDIO_PAD_H, 1, rgb(245, 248, 255));
            }
        }
    }

    // Selected track, gain & stereo toggle row
    let sel_t = audio.selected_track.min(3);
    draw_button(
        fb,
        AUDIO_SEL_TRACK_BTN,
        &format!("TRK:{}", AudioPatternState::track_name(sel_t)),
        accent,
        true,
    );
    draw_button(fb, AUDIO_GAIN_DEC_BTN, "-", accent, false);
    draw_button(fb, AUDIO_GAIN_INC_BTN, "+", accent, false);
    let gain_pct = (audio.track_gain[sel_t] * 100.0).round() as i32;
    fb.draw_text(149, 246, 1, &format!("G:{gain_pct}%"), rgb(228, 236, 248));
    draw_button(
        fb,
        AUDIO_FX_BTN,
        audio.master_fx.short_label(),
        rgb(245, 190, 92),
        audio.master_fx != crate::studio_shell::AudioMasterFx::Clean,
    );
    draw_button(
        fb,
        AUDIO_STEREO_BTN,
        if audio.stereo_export {
            "STEREO"
        } else {
            "MONO"
        },
        rgb(96, 224, 168),
        audio.stereo_export,
    );

    // 8-band spectrum bars
    let spec_y_bottom = 306;
    let spec_max_h = 38;
    fb.fill_rounded_rect(32, 264, 278, 46, 4, rgb(18, 22, 30));
    for (b, &val) in audio.spectrum_bands.iter().enumerate() {
        let bar_h = ((val.clamp(0.0, 1.0) * spec_max_h as f32).round() as i32).max(2);
        let bx = 42 + b as i32 * 33;
        let by = spec_y_bottom - bar_h;
        let bar_col = if b < 2 {
            accent
        } else if b < 5 {
            rgb(96, 224, 168)
        } else {
            rgb(112, 198, 245)
        };
        fb.fill_rect(bx, by, 24, bar_h, bar_col);
    }

    fb.draw_text(
        32,
        318,
        1,
        &format!(
            "{} B PK:{:.2} STEP:{:02}",
            audio.last_wav_bytes, audio.last_peak, audio.playhead_step
        ),
        rgb(168, 218, 198),
    );
    draw_button(
        fb,
        AUDIO_DAW_V2_BTN,
        "DAW V2",
        rgb(110, 212, 245),
        view.interactive.daw_ui.active,
    );
    draw_button(fb, AUDIO_OPEN_MIX, "REOPEN MIX", accent, false);
}

pub(super) fn render_media_panel(
    fb: &mut StudioFramebuffer,
    view: &ModePanelView<'_>,
    accent: u32,
) {
    draw_button(fb, MEDIA_CUT_BTN, "REOPEN CUT", accent, false);
    let media = &view.interactive.media;
    draw_button(
        fb,
        MEDIA_PLAY_BTN,
        if media.playing { "PAUSE" } else { "PLAY" },
        accent,
        media.playing,
    );
    draw_button(fb, MEDIA_CLIP_BTN, "CLIP>", accent, false);
    draw_button(fb, MEDIA_SPLIT_BTN, "SPLIT", accent, false);
    draw_button(fb, MEDIA_EDL_BTN, "EDL", accent, false);
    draw_button(fb, MEDIA_MP4_BTN, "MP4", rgb(245, 168, 72), true);

    let sel = media.clips.get(media.selected_clip_idx);
    let len_lbl = sel.map_or_else(
        || "LEN:--".to_string(),
        |c| format!("LEN:{:.1}S", c.duration_sec),
    );
    let db_lbl = sel.map_or_else(|| "DB:--".to_string(), |c| format!("DB:{:+.0}", c.gain_db));
    fb.draw_text(32, 176, 1, &len_lbl, rgb(228, 236, 248));
    draw_button(fb, MEDIA_TRIM_DEC_BTN, "-", accent, false);
    draw_button(fb, MEDIA_TRIM_INC_BTN, "+", accent, false);
    fb.draw_text(204, 176, 1, &db_lbl, rgb(228, 236, 248));
    draw_button(fb, MEDIA_GAIN_DEC_BTN, "-", accent, false);
    draw_button(fb, MEDIA_GAIN_INC_BTN, "+", accent, false);

    // Multi-track live timeline (`groups/shell/timeline`: Anim + Audio + Video)
    fb.fill_rounded_rect(
        MEDIA_TIMELINE_RECT.x,
        MEDIA_TIMELINE_RECT.y,
        MEDIA_TIMELINE_RECT.w,
        MEDIA_TIMELINE_RECT.h,
        4,
        rgb(18, 22, 30),
    );
    fb.stroke_rounded_rect(
        MEDIA_TIMELINE_RECT.x,
        MEDIA_TIMELINE_RECT.y,
        MEDIA_TIMELINE_RECT.w,
        MEDIA_TIMELINE_RECT.h,
        4,
        rgb(50, 62, 82),
    );
    let total_t = media.timeline_len_sec.max(1.0);
    let tv = view.timeline_view;
    let track_colors = [rgb(245, 168, 72), rgb(96, 212, 162), rgb(98, 176, 242)];
    let track_tags = ["ANM", "AUD", "VID"];
    for (t_idx, track) in tv.timeline.tracks.iter().take(3).enumerate() {
        let track_y = MEDIA_TIMELINE_RECT.y + 4 + (t_idx as i32) * 24;
        let base_col = track_colors[t_idx];
        fb.draw_text(
            MEDIA_TIMELINE_RECT.x + 3,
            track_y + 6,
            1,
            track_tags[t_idx],
            rgb(156, 172, 198),
        );
        let clip_x0 = MEDIA_TIMELINE_RECT.x + 28;
        let clip_w_total = MEDIA_TIMELINE_RECT.w - 32;
        for (c_idx, clip) in track.clips.iter().enumerate() {
            let start_s = clip.start.0 as f32 / TICKS_PER_SECOND as f32;
            let dur_s = clip.len.0 as f32 / TICKS_PER_SECOND as f32;
            let cx = clip_x0 + ((start_s / total_t) * clip_w_total as f32).round() as i32;
            let cw = (((dur_s / total_t) * clip_w_total as f32).round() as i32)
                .clamp(8, (clip_x0 + clip_w_total - cx).max(8));
            let is_sel =
                t_idx == 2 && c_idx == (media.selected_clip_idx % track.clips.len().max(1));
            fb.fill_rounded_rect(cx, track_y, cw.saturating_sub(2).max(6), 20, 3, base_col);
            if is_sel {
                fb.stroke_rounded_rect(
                    cx,
                    track_y,
                    cw.saturating_sub(2).max(6),
                    20,
                    3,
                    rgb(248, 240, 168),
                );
            }
            fb.draw_text(
                cx + 4,
                track_y + 6,
                1,
                &truncate(&clip.name, 7),
                rgb(16, 20, 28),
            );
        }
        for chan in &track.channels {
            for key in &chan.keys {
                let kt = key.time.0 as f32 / TICKS_PER_SECOND as f32;
                let kx = clip_x0
                    + ((kt / total_t) * clip_w_total as f32)
                        .round()
                        .clamp(0.0, (clip_w_total - 2) as f32) as i32;
                fb.fill_rect(kx - 1, track_y + 13, 3, 5, rgb(252, 244, 176));
            }
        }
    }

    let clip_x0 = MEDIA_TIMELINE_RECT.x + 28;
    let clip_w_total = MEDIA_TIMELINE_RECT.w - 32;
    let ph_secs = tv.playhead.0 as f32 / TICKS_PER_SECOND as f32;
    let ph_x = clip_x0
        + ((ph_secs / total_t) * clip_w_total as f32)
            .round()
            .clamp(0.0, (clip_w_total - 2) as f32) as i32;
    fb.fill_rect(
        ph_x,
        MEDIA_TIMELINE_RECT.y + 2,
        2,
        MEDIA_TIMELINE_RECT.h - 4,
        rgb(252, 244, 164),
    );

    let sel_name = sel.map_or("<none>", |c| c.name.as_str());
    fb.draw_text(
        32,
        282,
        1,
        &format!(
            "CLIP: {} ({}C) | UNDO:{}",
            truncate(sel_name, 12),
            media.clips.len(),
            view.timeline_sample.undo_depth
        ),
        rgb(220, 232, 248),
    );
    fb.draw_text(
        32,
        298,
        1,
        &format!(
            "ANM:{:.2} AUD:{:+.2} VID:F{}",
            view.timeline_sample.anim_value,
            view.timeline_sample.audio_sample,
            view.timeline_sample.video_frame
        ),
        rgb(245, 212, 132),
    );
    fb.draw_text(
        32,
        314,
        1,
        &format!(
            "EDL:{} MP4:{} {:.1}S",
            media.last_edl_bytes, media.last_mp4_bytes, ph_secs
        ),
        rgb(174, 212, 232),
    );
    fb.draw_text(
        32,
        328,
        1,
        &truncate(view.mode_status, 44),
        rgb(142, 222, 168),
    );
}
