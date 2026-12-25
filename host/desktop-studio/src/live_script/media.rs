//! Build timelines with bound footage for live delivery and movie export.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;

use asset_db::AssetDb;

use super::{LiveOutput, LiveRun, run_name};
use crate::DesktopStudioApp;
use crate::bridge_jobs::BridgeJobContext;
use crate::iw6_script::{clean, parse_f64};
use crate::live_adapters::media_delivery::{MediaDeliveryOptions, deliver_media_workspace};
use crate::media_delivery::audio_mixdown::MixdownSpec;
use crate::media_delivery::deliver::{DeliveryConfig, DeliveryJob, DeliveryReport};
use crate::media_delivery::manifest_path_for;
use crate::media_delivery::movie_sink::MovieAudioCodec;
use crate::media_import::{Footage, MediaAccess, check_video_header, footage_metadata};
use crate::media_workspace::{
    MediaWorkspace, MediaWorkspaceConfig, clip_frames, workspace_with_footage,
};
use crate::nle_delivery_bridge;
use crate::verb_registry;

pub(super) fn prepare_media_delivery(
    app: &DesktopStudioApp,
    name: &str,
    target_lufs: Option<&&str>,
) -> Result<LiveRun, String> {
    let name = run_name(name)?;
    nle_delivery_bridge::validate_delivery_name(&name).map_err(|e| e.to_string())?;
    let mut options = MediaDeliveryOptions::ebu_r128(&name);
    if let Some(target) = target_lufs {
        options.target_lufs = parse_f64(target, "target_lufs")?;
    }
    // Carry the edit, bindings and presentation settings. In particular, do
    // not probe footage or copy a decoder, preview cache or mixed PCM here.
    let media = app.workspace.interactive.media.clone();
    let open = app
        .media_workspace
        .as_ref()
        .map(|live| live.snapshot_state());
    let config = open
        .as_ref()
        .map_or(MediaWorkspaceConfig::LIVE, |state| state.config);
    // A saved edit may be much longer than the delivery window. Reject that
    // case before allocating PCM. Keep short/empty edit diagnostics in the bridge.
    let frames = media
        .clips
        .iter()
        .map(|clip| {
            let (start, len) = clip_frames(clip, config.fps);
            start.saturating_add(len)
        })
        .max()
        .unwrap_or(0);
    if frames > nle_delivery_bridge::MAX_PROGRAM_SECS * u64::from(config.fps) {
        nle_delivery_bridge::validate_program_length(frames, config.fps)
            .map_err(|e| e.to_string())?;
    }
    crate::project_docs::media_ws::validate_live_audio_budget(&media, config)?;
    let mut bound = app.media_import.bindings(&media.clips);
    let access = delivery_access(&mut bound, app.media_import.access.clone())?;
    Ok(LiveRun {
        area: "media",
        name,
        bridge: Box::new(move |ctx, dir, db| {
            // Audio is validated while loading it into the timeline. Check
            // every video header, even when the poster skips the clip.
            for clip in &media.clips {
                if clip.track == 0
                    && let Some(file) = bound.get(&clip.id)
                {
                    ctx.live_step(0.01, "checking bound video")?;
                    check_video_header(&file.path, &access)?;
                }
            }
            ctx.live_step(0.02, "building the media timeline")?;
            let checkpoint = |path: &Path| {
                ctx.live_step(0.05, "reading bound audio")?;
                access.check(path)?;
                // Authorization and file checks can themselves block.
                if ctx.is_cancelled() {
                    return Err("cancelled".into());
                }
                Ok(())
            };
            let mut workspace =
                workspace_with_footage(&media, config, &bound, &access, Some(&checkpoint))?;
            if let Some(open) = open {
                ctx.live_step(0.08, "applying grade, display and title")?;
                workspace.set_grade(open.grade)?;
                workspace.set_display(open.display)?;
                if let Some((title, start)) = open.title {
                    workspace.set_title(title, start)?;
                }
            }
            let result = run_media_delivery(ctx, &mut workspace, &options, dir.begin()?, db)?;
            for file in bound.values() {
                access.check(&file.path)?;
            }
            Ok(result)
        }),
    })
}

/// Retain the caller's grant and the file revision selected at dispatch.
/// Every open and cached use must satisfy both checks. Metadata detects
/// stale inputs without decoding on the UI thread. It does not lock files.
fn delivery_access(
    bound: &mut BTreeMap<u32, Footage>,
    original: MediaAccess,
) -> Result<MediaAccess, String> {
    let mut revisions = BTreeMap::new();
    for file in bound.values_mut() {
        if file.path.is_relative() {
            // Only interactive documents can still have unresolved paths.
            original.check(&file.path)?;
            file.path = std::path::absolute(&file.path).map_err(|e| e.to_string())?;
        }
        if let std::collections::btree_map::Entry::Vacant(entry) =
            revisions.entry(file.path.clone())
        {
            let meta = footage_metadata(&file.path, &original)?;
            entry.insert(super::Entry::from_path(&file.path, meta)?);
        }
    }
    Ok(MediaAccess::new(move |path| {
        let before = revisions.get(path).ok_or("unknown delivery source")?;
        let now = super::Entry::from_path(path, footage_metadata(path, &original)?)?;
        if !super::same_revision(before, &now) {
            return Err(format!(
                "media source changed during delivery: {}",
                path.display()
            ));
        }
        Ok(())
    }))
}

/// The media clip list as a timeline that plays bound files. Fails when one of
/// them is missing or cannot be decoded.
fn footage_timeline(
    app: &DesktopStudioApp,
    config: MediaWorkspaceConfig,
) -> Result<MediaWorkspace, String> {
    let media = &app.workspace.interactive.media;
    crate::project_docs::media_ws::validate_live_audio_budget(media, config)?;
    if let Some(problem) = app.media_footage().into_iter().find_map(|f| f.problem) {
        return Err(problem.to_string());
    }
    let bound = app.media_import.bindings(&media.clips);
    workspace_with_footage(media, config, &bound, &app.media_import.access, None)
}

fn run_media_delivery(
    ctx: &BridgeJobContext<'_>,
    workspace: &mut MediaWorkspace,
    options: &MediaDeliveryOptions,
    dir: &Path,
    db: &mut AssetDb,
) -> Result<LiveOutput, String> {
    ctx.live_step(0.1, "rendering the timeline and mix")?;
    let out = deliver_media_workspace(workspace, options, dir, db).map_err(|e| e.to_string())?;
    ctx.live_step(0.8, "collecting delivery artifacts")?;
    let uri = |role: &str| out.artifact(role).map_or("", |a| a.uri.as_str());
    Ok(LiveOutput {
        reply: format!(
            "manifest={};edl={};events={};frames={};lufs={:.2}",
            uri("manifest"),
            uri("edl"),
            out.events.len(),
            out.program_frames,
            out.loudness.integrated_lufs
        ),
        status: format!(
            "Live delivery {}: {} events, {} frames",
            out.name,
            out.events.len(),
            out.program_frames
        ),
        files: out
            .artifacts
            .into_iter()
            .map(|artifact| (artifact.uri, artifact.path))
            .collect(),
    })
}

impl DesktopStudioApp {
    /// `media_deliver <out> [start end]`, playing the files clips are bound to.
    ///
    /// [`Self::deliver_media_4k`] renders generated content only, so it handles
    /// timelines without bound clips.
    pub(crate) fn deliver_media_movie(&mut self, tokens: &[&str]) -> Result<String, String> {
        if self
            .media_import
            .bindings(&self.workspace.interactive.media.clips)
            .is_empty()
        {
            return self.media_deliver_command(tokens);
        }
        let frame = |what: &str, text: &str| {
            text.parse::<u64>()
                .map_err(|_| format!("invalid {what} frame '{text}'"))
        };
        let (out, range) = match tokens {
            [_, out] => (*out, None),
            [_, out, start, end] => (*out, Some(frame("start", start)?..frame("end", end)?)),
            _ => {
                let usage = verb_registry::find("media_deliver").map_or("", |spec| spec.usage);
                return Err(format!("usage: {usage}"));
            }
        };
        let report = self.deliver_footage_movie(Path::new(out), range)?;
        let m = &report.manifest;
        Ok(format!(
            "frames={};size={}x{};video={};audio={};samples={};av_equal={};sha256={};manifest={}",
            m.frame_count,
            m.width,
            m.height,
            m.video_codec,
            m.audio_codec,
            m.audio_sample_count,
            m.av_duration_equal,
            m.sha256_hex,
            report
                .manifest_path
                .as_deref()
                .map_or_else(String::new, |p| p.display().to_string()),
        ))
    }

    /// As [`Self::deliver_media_4k`], from a timeline that plays bound files.
    fn deliver_footage_movie(
        &mut self,
        output: &Path,
        range: Option<Range<u64>>,
    ) -> Result<DeliveryReport, String> {
        let output = &self.named_path(output);
        let config = MediaWorkspaceConfig::LIVE;
        let timeline = footage_timeline(self, config)?;
        if timeline.frame_count() == 0 {
            return Err("Media timeline is empty".into());
        }
        let mixdown = MixdownSpec::from_media_workspace(&timeline)?;
        let codec = match output.extension() {
            Some(ext) if ext.eq_ignore_ascii_case("mov") => MovieAudioCodec::Pcm16,
            _ => MovieAudioCodec::Aac { bitrate_kbps: 256 },
        };
        let mut delivery = DeliveryConfig::uhd_4k(output, config.fps)
            .with_manifest_path(manifest_path_for(output))
            .with_audio_codec(codec);
        if let Some(range) = range {
            delivery = delivery.with_range(range);
        }
        let report = DeliveryJob::new(delivery)
            .and_then(|job| {
                job.with_export_sources(self.export_sources()).deliver(
                    timeline.edit(),
                    timeline.source().clone(),
                    &mixdown,
                    &mut |_| {},
                )
            })
            .map_err(|e| e.to_string())?;
        self.mode_status = format!(
            "Delivered {} ({} frames)",
            report.output_path.display(),
            report.movie.frames
        );
        Ok(report)
    }

    /// Every media clip with the file it plays, for the `media_footage` verb.
    pub(crate) fn media_footage_report(&self) -> String {
        let footage = self.media_footage();
        let clips = &self.workspace.interactive.media.clips;
        let mut reply = format!("clips={};bound={}", clips.len(), footage.len());
        for clip in clips {
            let kind = if clip.track == 0 { "video" } else { "audio" };
            let content = match footage.iter().find(|f| f.clip_id == clip.id) {
                None => "generated".to_owned(),
                Some(bound) => {
                    let mut text = clean(&bound.footage.path.display().to_string());
                    if let Some(problem) = &bound.problem {
                        text.push_str(&format!(" ({})", clean(&problem.to_string())));
                    }
                    text
                }
            };
            reply.push_str(&format!(
                ";{}:{kind}:{}={content}",
                clip.id,
                clean(&clip.name)
            ));
        }
        reply
    }
}
