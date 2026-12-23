//! Adapt the open DAW song and run its live mixdown.

use std::path::Path;

use asset_db::AssetDb;

use super::{LiveOutput, LiveRun, run_name};
use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::daw_mixdown_bridge::{self, DawMixdownSpec};
use crate::iw6_script::parse_f64;
use crate::live_adapters::daw_mixdown::{LiveMixdownOptions, live_mixdown_spec};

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
    let live = live_mixdown_spec(song, &options).map_err(|e| e.to_string())?;
    Ok(LiveRun {
        area: "daw",
        name,
        bridge: Box::new(move |ctx, dir, db| run_daw_mixdown(ctx, &live.spec, dir, db)),
    })
}

fn run_daw_mixdown(
    ctx: &BridgeJobContext<'_>,
    spec: &DawMixdownSpec,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "mixing stems and master audio")?;
    let out =
        daw_mixdown_bridge::run_daw_mixdown_bridge(spec, dir, db).map_err(|e| e.to_string())?;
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
