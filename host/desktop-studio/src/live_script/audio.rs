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
            run_daw_mixdown(ctx, &live.spec, dir, db)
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
