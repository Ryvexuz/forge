//! Adapt the open DAW song and run its live mixdown.

use std::path::Path;

use asset_db::AssetDb;

use super::{LiveOutput, LiveRun, run_name};
use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::daw_mixdown_bridge::{self, DawMixdownSpec};
use crate::iw6_script::parse_f64;
use crate::live_adapters::daw_mixdown::{LiveMixdownOptions, MixdownPlan};

pub(super) fn prepare_daw_mixdown(
    app: &DesktopStudioApp,
    name: &str,
    target_lufs: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    let song = app
        .daw_workspace()
        .ok_or("no DAW song is open (use daw_open or daw_load)")?;
    let mut options = LiveMixdownOptions::new(&name);
    if let Some(target) = target_lufs {
        options.target_lufs = parse_f64(target, "target_lufs")?;
    }
    let plan = MixdownPlan::capture(song, &options).map_err(|e| e.to_string())?;
    let project = song.project_snapshot();
    Ok(LiveRun {
        area: "daw",
        name,
        bridge: Box::new(move |ctx, dir, db| {
            ctx.live_step(0.01, "preparing DAW render")?;
            // Check cancellation on every plugin block, but only lock and
            // update the progress display when work advances.
            let mut previous = None;
            let live = plan
                .render(&project, |progress, phase| {
                    if previous != Some(progress) {
                        ctx.live_step(progress, phase)?;
                        previous = Some(progress);
                    } else if ctx.is_cancelled() {
                        return Err("cancelled".into());
                    }
                    Ok(())
                })
                .map_err(|e| e.to_string())?;
            drop(project);
            run_daw_mixdown(ctx, &live.spec, dir.begin()?, db)
        }),
    })
}

fn run_daw_mixdown(
    ctx: &BridgeJobContext<'_>,
    spec: &DawMixdownSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    let out = daw_mixdown_bridge::run_with_progress(spec, dir, db, |done, phase| {
        ctx.live_step(0.4 + 0.39 * done, phase)
            .map_err(daw_mixdown_bridge::DawMixdownError::DawSession)
    })
    .map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting mixdown files")?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    let loudness = &out.master_loudness;
    Ok(LiveOutput {
        reply: format!(
            "manifest={};master={};stems={};seconds={:.3};lufs={:.2};true_peak_dbtp={:.2}",
            uri("manifest"),
            uri("master_wav"),
            out.stems.len(),
            out.program_duration_secs,
            loudness.integrated_lufs,
            loudness.true_peak_dbtp
        ),
        status: format!(
            "Live mixdown {}: {} stems, {:.1} LUFS",
            out.name,
            out.stems.len(),
            loudness.integrated_lufs
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

#[cfg(test)]
mod mixdown_worker {
    use super::*;
    use crate::daw_mixdown_bridge::MAX_TOTAL_STEM_FRAMES;
    use crate::daw_workspace::{DAW_SAMPLE_RATE, samples_to_time};
    use crate::studio_shell::StudioId;
    use std::{sync::Arc, time::Instant};
    use timeline::time::Time;

    fn studio() -> DesktopStudioApp {
        let mut app = DesktopStudioApp::new_cpu_preview();
        app.select_studio(StudioId::Audio);
        app.open_daw_workspace().unwrap();
        app
    }

    #[test]
    fn queued_mix_holds_the_same_project_allocation_until_cancelled_or_consumed() {
        let mut app = studio();
        let ws = app.daw_workspace_mut().unwrap();
        let count = 8 * DAW_SAMPLE_RATE as usize;
        ws.record_audio_take("input", Time(0), &vec![[4, -3]; count])
            .unwrap();
        let take = ws.take_buffer_handle("input").unwrap().clone();
        let song = ws.project_snapshot();
        let initial_refs = Arc::strong_count(&song);
        let sample_refs = take.strong_count();
        let now = Instant::now();
        let pending = prepare_daw_mixdown(&app, "mix", None).unwrap();
        eprintln!(
            "captured {} source bytes in {:?}, project refs {} -> {}",
            take.byte_len(),
            now.elapsed(),
            initial_refs,
            Arc::strong_count(&song)
        );
        assert_eq!(Arc::strong_count(&song), initial_refs + 1);
        assert_eq!(take.strong_count(), sample_refs);

        // The workspace can fork for a new edit while the pending job still
        // owns the original. Discarding the job releases the original.
        let original = Arc::downgrade(&song);
        drop(song);
        let ws = app.daw_workspace_mut().unwrap();
        ws.set_strip_gain("input", 0.5).unwrap();
        assert_eq!(ws.strip_gain("input").unwrap(), Some(0.5));
        assert!(take.ptr_eq(ws.take_buffer_handle("input").unwrap()));
        assert_eq!(original.strong_count(), 1);
        assert!(
            original
                .upgrade()
                .unwrap()
                .strips()
                .next()
                .unwrap()
                .1
                .gain
                .is_empty()
        );
        drop(pending);
        assert!(original.upgrade().is_none());
    }

    #[test]
    fn preflight_checks_settings_and_frame_padding_before_rendering() {
        let mut app = studio();
        // Ten short takes on a 50 s timeline meet the existing aggregate
        // budget exactly. One extra sample requires a whole new video frame.
        let samples = 50 * i64::from(DAW_SAMPLE_RATE);
        assert_eq!(samples as u64 * 10, MAX_TOTAL_STEM_FRAMES);
        let ws = app.daw_workspace_mut().unwrap();
        ws.set_duration(samples_to_time(samples).unwrap()).unwrap();
        for i in 0..10 {
            ws.record_audio_take(&format!("input{i}"), Time(0), &[[4, -3]; 8])
                .unwrap();
        }
        drop(prepare_daw_mixdown(&app, "exact", None).unwrap());
        let refuse = |app: &DesktopStudioApp, target: Option<&str>, expected: &str| {
            let err = match prepare_daw_mixdown(app, "rejected", target.as_ref()) {
                Ok(_) => panic!("queued invalid mixdown, expected {expected}"),
                Err(reason) => reason,
            };
            assert!(err.contains(expected), "{err}");
        };
        refuse(&app, Some("0"), "target_lufs");
        app.daw_workspace_mut()
            .unwrap()
            .set_duration(samples_to_time(samples + 1).unwrap())
            .unwrap();
        refuse(
            &app,
            None,
            "total stem sample frames 24019200 exceeds cap 24000000",
        );
    }
}
